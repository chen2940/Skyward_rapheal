#define _GNU_SOURCE
#include <errno.h>
#include <grp.h>
#include <arpa/inet.h>
#include <fcntl.h>
#include <linux/prctl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

static int check_sandbox(char *const env[])
{
    pid_t child = fork();
    if (child < 0)
        return -1;
    if (!child) {
        char *const test[] = {"/usr/bin/bwrap", "--unshare-user", "--unshare-pid", "--unshare-ipc",
            "--unshare-uts", "--unshare-net", "--ro-bind", "/", "/", "--proc", "/proc",
            "--dev", "/dev", "/usr/bin/bwrap", "--version", NULL};
        dup2(STDERR_FILENO, STDOUT_FILENO);
        execve(test[0], test, env);
        _exit(127);
    }
    int status;
    return waitpid(child, &status, 0) == child && WIFEXITED(status) && !WEXITSTATUS(status) ? 0 : -1;
}

static int enter_runtime(const char *root, int online)
{
    if (unshare(CLONE_NEWNS | (online ? 0 : CLONE_NEWNET)) ||
        mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL))
        return -1;
    if (online && mount(root, root, NULL, MS_BIND, NULL))
        return -1;
    if (chdir(root) || (online && mount(".", "/", NULL, MS_MOVE, NULL)))
        return -1;
    return chroot(".") || chdir("/") ? -1 : 0;
}

static void enter_pid_namespace(void)
{
    if (unshare(CLONE_NEWPID)) {
        perror("WebKit PID namespace");
        exit(3);
    }
    pid_t child = fork();
    if (child < 0) {
        perror("WebKit namespace init");
        exit(3);
    }
    if (!child)
        return;
    int status;
    pid_t done;
    do {
        done = waitpid(child, &status, 0);
    } while (done < 0 && errno == EINTR);
    exit(done == child ? (WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status)) : 3);
}

int main(int argc, char **argv)
{
    const struct rlimit no_core = {0, 0};
    const int online = argc == 6 && !strcmp(argv[4], "--online");
    if (argc != 2 && argc != 4 && !online)
        return 2;
    struct in_addr dns;
    if (online && inet_pton(AF_INET, argv[5], &dns) != 1)
        return 2;
    if (online)
        enter_pid_namespace();
    if (enter_runtime(argv[1], online) ||
        mount("proc", "/proc", "proc", (online ? 0 : MS_RDONLY) | MS_NOSUID | MS_NODEV | MS_NOEXEC, "hidepid=2")) {
        perror("WebKit isolation");
        return 3;
    }
    if (online) {
        int fd = open("/etc/resolv.conf", O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC, 0644);
        if (fd < 0 || dprintf(fd, "nameserver %s\noptions timeout:2 attempts:2\n", argv[5]) < 0 || close(fd)) {
            perror("WebKit DNS configuration");
            return 3;
        }
    }
    if (
        setrlimit(RLIMIT_CORE, &no_core) || prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) ||
        setgroups(0, NULL) || setresgid(65534, 65534, 65534) || setresuid(65534, 65534, 65534)) {
        perror("WebKit privilege drop");
        return 3;
    }
    char *const args[] = {argc >= 4 ? "/usr/bin/skyward-webview-session" : "/usr/bin/skyward-webview-probe",
        argc >= 4 ? argv[2] : NULL, argc >= 4 ? argv[3] : NULL, online ? "--online" : NULL, NULL};
    char *const env[] = {
        "HOME=/tmp", "XDG_RUNTIME_DIR=/tmp/runtime", "PATH=/usr/bin", "LANG=C.UTF-8",
        "GIO_USE_VFS=local", "GSETTINGS_BACKEND=memory", "LIBGL_ALWAYS_SOFTWARE=1", "EGL_PLATFORM=surfaceless",
        "WEBKIT_SKIA_ENABLE_CPU_RENDERING=1",
        "WEBKIT_DISABLE_DMABUF_ATLAS=1", "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt",
        online ? NULL : "WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1", NULL
    };
    if (online && check_sandbox(env)) {
        fputs("WebKit online mode requires functional user/PID/IPC namespaces and bubblewrap\n", stderr);
        return 7;
    }
    execve(args[0], args, env);
    perror("start WebKit fixture");
    return 4;
}
