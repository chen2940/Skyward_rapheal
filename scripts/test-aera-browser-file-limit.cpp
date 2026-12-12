#define main browser_jail_main
#include "aera-browser-jail.cpp"
#undef main

static void Test(bool disk_downloads) {
    char path[] = "/tmp/skyward-aera-file-limit-test-XXXXXX";
    const int file = mkstemp(path);
    Check(file >= 0 && unlink(path) == 0, "create file size fixture");
    const pid_t child = fork();
    Check(child >= 0, "fork file size fixture");
    constexpr off_t limit = 256U << 20;
    constexpr off_t large_offset = (off_t{4} << 30) + 1;
    if (child == 0) {
        LimitBrowserFiles(disk_downloads);
        Check(pwrite(file, "x", 1, limit - 1) == 1, "write below the former cap");
        if (disk_downloads) {
            Check(pwrite(file, "y", 1, limit) == 1, "write beyond the former cap");
            Check(pwrite(file, "z", 1, large_offset) == 1, "write past 4 GiB");
        } else {
            Check(pwrite(file, "y", 1, limit) == -1 && errno == EFBIG, "enforce the cap without disk downloads");
        }
        _exit(0);
    }
    int status;
    Check(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0, "file size fixture child");
    struct stat info{};
    Check(fstat(file, &info) == 0 && info.st_size == (disk_downloads ? large_offset + 1 : limit), "check fixture size");
    close(file);
}

int main() {
    Test(false);
    Test(true);
    puts("AERA Browser: disk download writes past 4 GiB; non-download session stops at 256 MiB");
}
