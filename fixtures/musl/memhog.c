// memhog BASE CHILDREN MB: touches BASE MiB, forks CHILDREN processes (which share those pages)
// that each touch MB MiB of their own and keep it until all have theirs or are gone, for the killer
// to look at, and reports how they ended. A fourth argument fills with
// zeros, which Windows forgets once it trims the page.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile int fill = 1;

static void touch(long mb) {
    char *p = malloc(mb << 20);
    if (!p) { puts("enomem"); exit(3); }
    memset(p, fill, mb << 20);
    __asm__ volatile("" : : "r"(p) : "memory");
}

int main(int argc, char **argv) {
    if (argc < 4) return 2;
    if (argc > 4) fill = 0;
    long base = atol(argv[1]), n = atol(argv[2]), mb = atol(argv[3]);
    setvbuf(stdout, NULL, _IONBF, 0);
    touch(base);
    if (n == 0) sleep(1);
    // Nobody writes: each end of file says that all the others closed it.
    int busy[2], hold[2];
    char c;
    if (pipe(busy) || pipe(hold)) return 4;
    for (long i = 0; i < n; i++) {
        if (fork() == 0) {
            close(hold[1]);
            touch(mb);
            close(busy[1]);
            read(hold[0], &c, 1);
            _exit(0);
        }
    }
    close(busy[1]);
    read(busy[0], &c, 1);
    if (n) sleep(2);
    close(hold[1]);
    int status, ok = 0, killed = 0;
    while (wait(&status) > 0) {
        if (WIFSIGNALED(status) && WTERMSIG(status) == 9) killed++;
        else if (status == 0) ok++;
    }
    printf("ok=%d killed=%d\n", ok, killed);
    return 0;
}
