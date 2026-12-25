// squeeze IDLE NEW PASSES: one process fills IDLE MiB and rests; another, started before that,
// then touches NEW MiB PASSES times over. Under a memory limit that the first one takes up, the
// second still gets room: what rests is what goes to swap.
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void touch(volatile char *p, size_t n, char v) {
    for (size_t i = 0; i < n; i += 4096)
        p[i] = v;
}

int main(int argc, char **argv) {
    if (argc < 4)
        return 2;
    size_t idle = (size_t)atol(argv[1]) << 20, new = (size_t)atol(argv[2]) << 20;
    int passes = atoi(argv[3]), full[2];
    if (pipe(full))
        return 2;
    pid_t child = fork();
    if (child == 0) {
        char b;
        read(full[0], &b, 1);
        volatile char *p = malloc(new);
        struct timespec a, z;
        clock_gettime(CLOCK_MONOTONIC, &a);
        for (int i = 0; i < passes; i++)
            touch(p, new, i + 1);
        clock_gettime(CLOCK_MONOTONIC, &z);
        printf("%ld ms\n", (z.tv_sec - a.tv_sec) * 1000 + (z.tv_nsec - a.tv_nsec) / 1000000);
        fflush(stdout);
        _exit(0);
    }
    volatile char *p = malloc(idle);
    touch(p, idle, 1);
    write(full[1], "x", 1);
    int status;
    waitpid(child, &status, 0);
    printf("status %#x\n", status);
    return p[0] - 1;
}
