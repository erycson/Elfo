// starve GIB [MIB]: a process maps GIB pieces of 1 GiB and touches the last ones, while another one
// answers questions. When there is no memory to back a page that was promised, the one that asked
// for so much is killed; the other, and whoever waits for both, go on.
// With MIB it writes that much ordinary memory, which is for a container with a limit.
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    int gib = argc > 1 ? atoi(argv[1]) : 1, mib = argc > 2 ? atoi(argv[2]) : 0, ask[2], answer[2], status;
    char b = 0;
    pipe(ask);
    pipe(answer);
    pid_t other = fork();
    if (other == 0) {
        close(ask[1]);
        while (read(ask[0], &b, 1) == 1)
            write(answer[1], &b, 1);
        _exit(0);
    }
    pid_t hog = fork();
    if (hog == 0) {
        for (int i = 0; i < mib; i++) {
            volatile char *p = malloc(1 << 20);
            for (int at = 0; at < 1 << 20; at += 4096)
                p[at] = 1;
        }
        enum { TOUCHED = 32 };
        char *last[TOUCHED] = {0};
        for (int i = 0; i < gib; i++) {
            char *p = mmap(0, 1 << 30, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if (p == MAP_FAILED)
                _exit(4);
            last[i % TOUCHED] = p;
        }
        for (int i = 0; i < TOUCHED; i++)
            for (long at = 0; last[i] && at < 1L << 30; at += 65536)
                last[i][at] = 1;
        _exit(0);
    }
    waitpid(hog, &status, 0);
    printf("hog %#x\n", status);
    write(ask[1], "x", 1);
    read(answer[0], &b, 1);
    close(ask[1]);
    waitpid(other, &status, 0);
    printf("other answers %c, status %#x\n", b, status);
    return 0;
}
