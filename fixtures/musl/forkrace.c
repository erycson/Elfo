// Forks over and over while the loader's own threads are busy: the O_ASYNC watcher (`sigio`)
// here, and with `serve` the HEALTHCHECK and `docker exec` threads of the container.
// A child that inherits a lock of one of them never ends.
#define _GNU_SOURCE
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void forks(int n) {
    for (int i = 0; i < n; i++) {
        pid_t pid = fork();
        if (pid == 0) {
            int p[2];
            if (pipe(p)) _exit(1);
            fcntl(p[0], F_SETFL, O_ASYNC | O_NONBLOCK);
            fcntl(p[0], F_SETFL, 0);
            close(p[0]);
            close(p[1]);
            _exit(0);
        }
        int status = 0;
        if (pid < 0 || waitpid(pid, &status, 0) != pid || status) {
            printf("fork %d: pid %d status %d\n", i, (int)pid, status);
            exit(1);
        }
    }
}

int main(int argc, char **argv) {
    signal(SIGIO, SIG_IGN);
    int fd[2];
    if (pipe(fd)) return 1;
    fcntl(fd[0], F_SETOWN, getpid());
    fcntl(fd[0], F_SETFL, O_ASYNC);
    forks(argc > 1 ? atoi(argv[1]) : 500);
    puts("ok");
    return 0;
}
