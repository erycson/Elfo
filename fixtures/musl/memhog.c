// memhog BASE CHILDREN MB: touches BASE MiB, forks CHILDREN processes (which share those pages)
// that each touch MB MiB of their own, and reports how they ended.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static void touch(long mb) {
    char *p = malloc(mb << 20);
    if (!p) { puts("enomem"); exit(3); }
    memset(p, 1, mb << 20);
    __asm__ volatile("" : : "r"(p) : "memory");
}

int main(int argc, char **argv) {
    if (argc != 4) return 2;
    long base = atol(argv[1]), n = atol(argv[2]), mb = atol(argv[3]);
    setvbuf(stdout, NULL, _IONBF, 0);
    touch(base);
    if (n == 0) sleep(1);
    for (long i = 0; i < n; i++) {
        if (fork() == 0) {
            touch(mb);
            sleep(2);
            _exit(0);
        }
    }
    int status, ok = 0, killed = 0;
    while (wait(&status) > 0) {
        if (WIFSIGNALED(status) && WTERMSIG(status) == 9) killed++;
        else if (status == 0) ok++;
    }
    printf("ok=%d killed=%d\n", ok, killed);
    return 0;
}
