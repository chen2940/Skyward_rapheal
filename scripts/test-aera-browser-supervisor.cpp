#define main browser_jail_main
#include "aera-browser-jail.cpp"
#undef main
#include <sys/file.h>
#include <sys/socket.h>

static void Test(const char *path, int mode, int exit_code) {
    const int lock = open(path, O_RDWR | O_CLOEXEC);
    Check(lock >= 0 && flock(lock, LOCK_EX | LOCK_NB) == 0, "initial device lock");
    Check(flock(lock, LOCK_UN) == 0, "unlock test device");
    int channel[2];
    Check(socketpair(AF_UNIX, SOCK_SEQPACKET, 0, channel) == 0, "test IPC");
    const pid_t launcher = fork();
    Check(launcher >= 0, "test launcher");
    if (launcher == 0) {
        close(lock);
        close(channel[0]);
        Check(dup2(channel[1], 4) == 4, "test IPC worker FD");
        if (channel[1] != 4) close(channel[1]);
        Supervise(false);
        int ready[2];
        Check(pipe(ready) == 0, "test child readiness pipe");
        const pid_t helper = fork();
        Check(helper >= 0, "test helper");
        if (helper == 0) {
            close(4);
            close(ready[0]);
            const int device = open(path, O_RDWR);
            Check(device >= 0 && flock(device, LOCK_EX | LOCK_NB) == 0, "helper holds device lock");
            Check(setsid() >= 0, "test a helper outside the process group");
            Check(write(ready[1], "R", 1) == 1, "helper ready");
            close(ready[1]);
            for (;;) pause();
        }
        close(ready[1]);
        char command;
        Check(read(ready[0], &command, 1) == 1 && command == 'R', "wait for device holder");
        close(ready[0]);
        Check(write(4, "R", 1) == 1, "worker ready");
        Check(read(4, &command, 1) == 1 && command == 'C', "worker receives Close");
        if (mode == 1) raise(SIGKILL);
        if (mode == 2) for (;;) pause();
        _exit(0);
    }
    close(channel[1]);
    char ready;
    Check(read(channel[0], &ready, 1) == 1 && ready == 'R', "wait until device is in use");
    Check(flock(lock, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK, "device still held inside worker namespace");
    Check(write(channel[0], "C", 1) == 1, "send Close");
    if (mode == 2) Check(kill(launcher, SIGTERM) == 0, "terminate unresponsive namespace");
    int status;
    Check(waitpid(launcher, &status, 0) == launcher && WIFEXITED(status) && WEXITSTATUS(status) == exit_code, "observe supervisor status");
    Check(flock(lock, LOCK_EX | LOCK_NB) == 0, "device released before supervisor was reaped");
    close(lock);
    close(channel[0]);
}

int main() {
    struct rlimit cores{0, 0};
    Check(setrlimit(RLIMIT_CORE, &cores) == 0, "test core limit");
    char path[] = "/tmp/skyward-aera-supervisor-test-XXXXXX";
    const int fixture = mkstemp(path);
    Check(fixture >= 0 && close(fixture) == 0, "create test device fixture");
    Test(path, 0, 0);
    Test(path, 1, 128 + SIGKILL);
    Test(path, 2, 128 + SIGKILL);
    Check(unlink(path) == 0, "clean up test fixture");
    puts("AERA Browser: graceful close, worker crash and forced teardown released the helper lock");
}
