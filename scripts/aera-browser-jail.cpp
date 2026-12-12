#include "jail_policy.hpp"
#include <arpa/inet.h>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <grp.h>
#include <sched.h>
#include <signal.h>
#include <string>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/wait.h>
#include <unistd.h>

constexpr uid_t kUid = 99090;
constexpr gid_t kInet = 3003;
constexpr unsigned long kPrivate = MS_NOSUID | MS_NODEV | MS_NOEXEC;
constexpr int kJailSetup = 79, kDeviceMissing = 80, kDeviceAccess = 81, kWorkerExec = 82;

static void Check(bool success, const char *operation, int code = kJailSetup) {
    if (success) return;
    struct {
        uint32_t header[6]{0x41525032, 34, 0, 0, 0, 0};
        char text[2048]{};
    } message;
    static_assert(sizeof(message) == 2072);
    const int error = errno;
    snprintf(message.text, sizeof(message.text), "Browser setup (%d): %s [errno %d]", code, operation, error);
    send(4, &message, sizeof(message), MSG_DONTWAIT | MSG_NOSIGNAL);
    errno = error;
    perror(operation);
    _exit(code);
}

static void Directory(const std::string &path) {
    if (mkdir(path.c_str(), 0755) != 0) Check(errno == EEXIST, "create browser directory");
    struct stat info{};
    Check(lstat(path.c_str(), &info) == 0 && S_ISDIR(info.st_mode) && info.st_uid == 0,
          "validate browser directory");
}

static void MountTmp(const std::string &path, unsigned long flags, const char *options) {
    Check(mount("tmpfs", path.c_str(), "tmpfs", flags, options) == 0, "browser tmpfs");
}

static void BindDevice(const std::string &root, const char *device, bool gpu = false) {
    int source = open(device, O_PATH | O_NOFOLLOW | O_CLOEXEC);
    struct stat info{};
    Check(source >= 0 && fstat(source, &info) == 0 && S_ISCHR(info.st_mode), device, gpu ? kDeviceMissing : kJailSetup);
    const auto dest = root + device;
    int file = open(dest.c_str(), O_CREAT | O_WRONLY | O_EXCL | O_CLOEXEC, 0600);
    Check(file >= 0 && close(file) == 0, "create browser device mountpoint");
    const auto path = "/proc/self/fd/" + std::to_string(source);
    Check(mount(path.c_str(), dest.c_str(), nullptr, MS_BIND, nullptr) == 0 &&
          mount(nullptr, dest.c_str(), nullptr, MS_BIND | MS_REMOUNT | MS_NOSUID | MS_NOEXEC, nullptr) == 0, device);
    close(source);
}

static void BindRecoveryFont(const std::string &root) {
    const int source = open("/skyward/MiSansVF.ttf", O_PATH | O_NOFOLLOW | O_CLOEXEC);
    struct stat info{};
    Check(source >= 0 && fstat(source, &info) == 0 && S_ISREG(info.st_mode) && info.st_uid == 0 &&
          (info.st_mode & 0022) == 0 && (info.st_mode & 0004) != 0, "validate Recovery font");
    const auto directory = root + "/usr/share/fonts/skyward";
    Check(mkdir(directory.c_str(), 0755) == 0, "create private browser font directory");
    const auto dest = directory + "/MiSans.ttf";
    const int file = open(dest.c_str(), O_CREAT | O_WRONLY | O_EXCL | O_CLOEXEC, 0644);
    Check(file >= 0 && close(file) == 0, "create browser font mountpoint");
    const auto path = "/proc/self/fd/" + std::to_string(source);
    Check(mount(path.c_str(), dest.c_str(), nullptr, MS_BIND, nullptr) == 0 &&
          mount(nullptr, dest.c_str(), nullptr, MS_BIND | MS_REMOUNT | MS_RDONLY | kPrivate, nullptr) == 0 &&
          close(source) == 0, "bind read-only browser font");
}

static bool DownloadSessionName(const std::string &name) {
    return name.size() == 12 && name.compare(0, 6, ".aera-") == 0 &&
           name.find_first_not_of("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz", 6) == std::string::npos;
}

static bool IsRamFilesystem(const struct statfs &fs) {
    return fs.f_type == 0x01021994 || fs.f_type == 0x858458f6; // tmpfs or ramfs
}

static bool BindDownloads(int inherited, const std::string &source, const std::string &dest) {
    struct stat original{}, current{};
    Check(fstat(inherited, &original) == 0 && S_ISDIR(original.st_mode) && original.st_uid == kUid &&
          (original.st_mode & 0777) == 0700, "validate browser download staging descriptor");
    const int local = open(source.c_str(), O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    Check(local >= 0 && fstat(local, &current) == 0, "reopen download staging in private namespace");
    if (original.st_dev != current.st_dev || original.st_ino != current.st_ino ||
        original.st_uid != current.st_uid || original.st_mode != current.st_mode) {
        errno = ESTALE;
        Check(false, "download staging changed during browser setup");
    }
    struct statfs fs{};
    Check(fstatfs(local, &fs) == 0, "inspect browser download filesystem");
    const auto local_path = "/proc/self/fd/" + std::to_string(local);
    Check(mount(local_path.c_str(), dest.c_str(), nullptr, MS_BIND, nullptr) == 0, "bind browser download staging");
    Check(mount(nullptr, dest.c_str(), nullptr, MS_BIND | MS_REMOUNT | kPrivate, nullptr) == 0, "restrict browser download mount");
    close(local);
    close(inherited);
    return !IsRamFilesystem(fs);
}

static void LimitBrowserFiles(bool disk_downloads) {
    // RLIMIT_FSIZE also covers disk downloads; writable RAM mounts keep their quotas.
    if (!disk_downloads) {
        const struct rlimit size{256U << 20, 256U << 20};
        Check(setrlimit(RLIMIT_FSIZE, &size) == 0, "browser file size limit");
    }
    Check(signal(SIGXFSZ, SIG_IGN) != SIG_ERR, "report oversized browser files as I/O errors");
}

static int ExitCode(int status) {
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}

static void Supervise(bool downloads) {
    struct sigaction action{};
    action.sa_handler = SIG_DFL;
    sigemptyset(&action.sa_mask);
    Check(sigaction(SIGCHLD, &action, nullptr) == 0 && sigaction(SIGTERM, &action, nullptr) == 0,
          "initialize browser supervisor signals");
    sigset_t signals;
    sigemptyset(&signals);
    sigaddset(&signals, SIGCHLD);
    sigaddset(&signals, SIGTERM);
    Check(sigprocmask(SIG_BLOCK, &signals, nullptr) == 0 && unshare(CLONE_NEWPID) == 0,
          "create browser process namespace");
    const pid_t namespace_init = fork();
    Check(namespace_init >= 0, "start browser namespace init");
    if (namespace_init == 0) {
        const pid_t worker = fork();
        Check(worker >= 0, "start browser worker");
        if (worker == 0) {
            Check(sigprocmask(SIG_UNBLOCK, &signals, nullptr) == 0, "restore worker signals");
            return;
        }
        close(3);
        close(4);
        if (downloads) close(5);
        for (;;) {
            int status;
            const pid_t ended = waitpid(-1, &status, 0);
            if (ended == worker) _exit(ExitCode(status));
            if (ended < 0 && errno != EINTR) _exit(kJailSetup);
        }
    }
    close(3);
    close(4);
    if (downloads) close(5);
    for (;;) {
        int status;
        const pid_t ended = waitpid(namespace_init, &status, WNOHANG);
        if (ended == namespace_init) _exit(ExitCode(status));
        if (ended < 0 && errno == EINTR) continue;
        Check(ended == 0, "wait for browser namespace");
        const int received = sigwaitinfo(&signals, nullptr);
        if (received < 0 && errno == EINTR) continue;
        Check(received >= 0, "wait for browser shutdown signal");
        if (received == SIGTERM) {
            Check(kill(namespace_init, SIGKILL) == 0 || errno == ESRCH, "terminate browser namespace");
        }
    }
}

int main(int argc, char **argv) {
    const bool font = argc > 3 && strcmp(argv[3], "--font") == 0;
    const int next = font ? 4 : 3;
    const bool downloads = argc == next + 1 && DownloadSessionName(argv[next]);
    if ((argc != next && !downloads) || getuid() != 0 || geteuid() != 0) return kJailSetup;
    const std::string root = argv[1];
    const std::string prefix = "/tmp/skyward-aera-web-";
    if (root.compare(0, prefix.size(), prefix) || root.size() != prefix.size() + 6 ||
        root.find_first_not_of("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz", prefix.size()) != std::string::npos) return kJailSetup;
    struct in_addr resolver{};
    if (inet_pton(AF_INET, argv[2], &resolver) != 1 || !resolver.s_addr) return kJailSetup;
    struct stat info{};
    struct statfs fs{};
    Check(lstat(root.c_str(), &info) == 0 && S_ISDIR(info.st_mode) && info.st_uid == 0 &&
          (info.st_mode & 0777) == 0700 && statfs(root.c_str(), &fs) == 0 &&
          IsRamFilesystem(fs), "private RAM runtime");
    Supervise(downloads);
    umask(0022);
    for (const auto *name : {"/etc", "/proc", "/dev", "/tmp", "/run"}) Directory(root + name);
    int dns = open((root + "/etc/resolv.conf").c_str(), O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC, 0644);
    Check(dns >= 0 && dprintf(dns, "nameserver %s\noptions timeout:2 attempts:2\n", argv[2]) > 0 && close(dns) == 0,
          "configure browser DNS");
    Check(unshare(CLONE_NEWNS | CLONE_NEWUTS | CLONE_NEWIPC) == 0 &&
          mount(nullptr, "/", nullptr, MS_REC | MS_PRIVATE, nullptr) == 0 &&
          sethostname("skyward-browser", 15) == 0, "private browser namespace");
    Check(mount(root.c_str(), root.c_str(), nullptr, MS_BIND, nullptr) == 0, "bind verified runtime");
    bool disk_downloads = false;
    if (downloads) {
        const auto dest = root + "/downloads";
        Directory(dest);
        disk_downloads = BindDownloads(5, std::string("/sdcard/Skyward/Download/") + argv[next] + "/incoming", dest);
    }
    BindRecoveryFont(root);
    MountTmp(root + "/tmp", kPrivate, "size=256M,mode=1777");
    MountTmp(root + "/run", kPrivate, "size=16M,mode=0700,uid=99090,gid=99090");
    MountTmp(root + "/dev", MS_NOSUID | MS_NOEXEC, "size=1M,mode=0755");
    Directory(root + "/dev/shm");
    MountTmp(root + "/dev/shm", kPrivate, "size=128M,mode=1777");
    for (const auto *device : {"/dev/null", "/dev/zero", "/dev/random", "/dev/urandom"}) BindDevice(root, device);
    BindDevice(root, "/dev/kgsl-3d0", true);
    if (lstat("/dev/dma_heap/system", &info) == 0) {
        Directory(root + "/dev/dma_heap");
        BindDevice(root, "/dev/dma_heap/system", true);
    } else {
        BindDevice(root, "/dev/ion", true);
    }
    Check(mount("proc", (root + "/proc").c_str(), "proc", kPrivate | MS_RDONLY, "hidepid=2") == 0, "private browser proc");
    int root_fd = open(root.c_str(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    Check(root_fd >= 0 && fchmod(root_fd, 0755) == 0 && fchdir(root_fd) == 0 &&
          mount(nullptr, ".", nullptr, MS_BIND | MS_REMOUNT | MS_RDONLY | MS_NOSUID | MS_NODEV, nullptr) == 0 &&
          chroot(".") == 0 && chdir("/") == 0 && close(root_fd) == 0, "read-only browser chroot");
    Check(lstat("/data", &info) != 0 && errno == ENOENT &&
          lstat("/sys", &info) != 0 && errno == ENOENT && lstat("/dev/block", &info) != 0 && errno == ENOENT,
          "validate inaccessible recovery paths");

    const struct rlimit no_core{0, 0}, files{512, 512}, processes{256, 256};
    Check(setrlimit(RLIMIT_CORE, &no_core) == 0 && setrlimit(RLIMIT_NOFILE, &files) == 0 &&
          setrlimit(RLIMIT_NPROC, &processes) == 0, "browser resource limits");
    LimitBrowserFiles(disk_downloads);
    for (int capability = 0; ; ++capability) {
        if (prctl(PR_CAPBSET_READ, capability, 0, 0, 0) < 0) {
            Check(errno == EINVAL, "read capability bounds");
            break;
        }
        Check(prctl(PR_CAPBSET_DROP, capability, 0, 0, 0) == 0, "drop browser capability bounds");
    }
    Check(prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0 && setgroups(1, &kInet) == 0 &&
          setresgid(kUid, kUid, kUid) == 0 && setresuid(kUid, kUid, kUid) == 0 &&
          prctl(PR_SET_DUMPABLE, 0, 0, 0, 0) == 0, "drop browser privileges");
    Check(access("/dev/kgsl-3d0", R_OK | W_OK) == 0 &&
          (access("/dev/dma_heap/system", R_OK) == 0 || access("/dev/ion", R_OK) == 0), "browser GPU permissions", kDeviceAccess);
    auto policy = aera_jail::Policy();
    sock_fprog filter{static_cast<unsigned short>(policy.size()), policy.data()};
    Check(prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &filter, 0, 0) == 0, "install browser filter");
    const char *const args[] = {"/usr/bin/aera-browser-worker", "--isolated-ipc-v1", nullptr};
    const char *const environment[] = {
        "PATH=/usr/bin", "HOME=/tmp", "TMPDIR=/tmp", "LANG=C.UTF-8", "XDG_RUNTIME_DIR=/run",
        "XDG_CACHE_HOME=/tmp/cache", "XDG_CONFIG_HOME=/tmp/config", "XDG_DATA_HOME=/tmp/data", "XDG_DATA_DIRS=/usr/share",
        "GSETTINGS_BACKEND=memory", "GIO_MODULE_DIR=/usr/lib/gio/modules", "GIO_USE_NETWORK_MONITOR=base", "GIO_USE_PROXY_RESOLVER=dummy",
        "VK_DRIVER_FILES=/usr/share/vulkan/icd.d/freedreno_icd.json", "MESA_LOADER_DRIVER_OVERRIDE=zink", "LIBGL_DRIVERS_PATH=/usr/lib/dri",
        "EGL_PLATFORM=surfaceless", "ZINK_DESCRIPTORS=lazy", "ZINK_DEBUG=sync,flushsync", "MESA_SHADER_CACHE_DISABLE=true",
        "GST_PLUGIN_SYSTEM_PATH=/usr/lib/gstreamer-1.0", "GST_PLUGIN_SCANNER=/usr/libexec/gstreamer-1.0/gst-plugin-scanner",
        "GST_REGISTRY=/tmp/gstreamer-registry.bin", "GST_REGISTRY_REUSE_PLUGIN_SCANNER=no",
        // Match the pipeline WebKit 2.52 already uses for MSE and blob media.
        "WEBKIT_GST_USE_PLAYBIN3=1",
        "ICU_DATA=/usr/share/icu/76.1", "FONTCONFIG_PATH=/etc/fonts", "XKB_CONFIG_ROOT=/usr/share/X11/xkb",
        font ? "FONTCONFIG_FILE=/skyward-font/fonts.conf" : "FONTCONFIG_FILE=/etc/fonts/fonts.conf", nullptr,
    };
    execve(args[0], const_cast<char *const *>(args), const_cast<char *const *>(environment));
    Check(false, "exec verified AERA Browser", kWorkerExec);
    return kWorkerExec;
}
