// Fixture: the two calls PostgreSQL needs. PR_SET_PDEATHSIG (the child asks for SIGUSR1 and its
// parent is killed) and sync_file_range.
#define _GNU_SOURCE
#include <fcntl.h>
#include <sys/mman.h>
#include <signal.h>
#include <stdio.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t got;
static void on_signal(int s) { got = s; }

int main(void) {
    int result[2], ready[2];
    if (pipe(result) || pipe(ready))
        return 1;
    pid_t middle = fork();
    if (middle == 0) {
        if (fork() == 0) {
            signal(SIGUSR1, on_signal);
            int sig = 0;
            if (prctl(PR_SET_PDEATHSIG, SIGUSR1) || prctl(PR_GET_PDEATHSIG, &sig))
                _exit(2);
            write(ready[1], "r", 1);
            while (!got)
                usleep(10000);
            char text[32];
            int n = snprintf(text, sizeof text, "asked %d got %d", sig, (int)got);
            write(result[1], text, n);
            _exit(0);
        }
        pause();
        _exit(0);
    }
    close(result[1]);
    char c, text[64] = {0};
    read(ready[0], &c, 1);
    kill(middle, SIGKILL);
    waitpid(middle, 0, 0);
    read(result[0], text, sizeof text - 1);
    puts(text);
    int fd = memfd_create("synced", 0);
    write(fd, "data", 4);
    int write_out = sync_file_range(fd, 0, 4, SYNC_FILE_RANGE_WRITE);
    int wait = sync_file_range(fd, 0, 4, SYNC_FILE_RANGE_WAIT_AFTER);
    int bad = sync_file_range(fd, 0, 4, 8);
    printf("sync %d %d %d\n", write_out, wait, bad);
    return 0;
}
