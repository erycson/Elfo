// Signals to a program that only computes, each as it comes back from the handler of the one before:
// none waits for a system call that it never makes.
#include <signal.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile int *shared;

static void count(int s) {
    shared[0]++;
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

int main(void) {
    enum { SIGNALS = 20000 };
    shared = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    signal(SIGUSR1, count);
    pid_t p = fork();
    if (!p)
        for (;;)
            shared[1]++;
    while (!shared[1])
        usleep(1000);
    int i = 0;
    for (double end = now() + 40; i < SIGNALS && now() < end; i++) {
        kill(p, SIGUSR1);
        double late = now() + 10;
        while (shared[0] == i && now() < late)
            ;
        if (shared[0] == i)
            break;
    }
    // On a slow machine fewer do.
    printf("lost %d enough %d\n", shared[0] != i, i > 100);
    fprintf(stderr, "%d signals\n", i);
    kill(p, SIGKILL);
    int status;
    waitpid(p, &status, 0);
    printf("ended by %d\n", WTERMSIG(status));
}
