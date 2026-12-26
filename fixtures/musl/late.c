/* A signal reaches a thread that makes no call from then on, however it was caught: coming back
   from a call, in a fault on memory it touches for the first time, or starting a handler. */
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

#define PAGES 64
static volatile int came, turn;
static int rounds;
static pthread_t reader;
static void on(int s) { came |= s == SIGUSR1 ? 1 : 2; }

static void *sender(void *arg) {
    for (int i = 1; i <= rounds; i++) {
        while (turn != i)
            ;
        for (volatile int k = i * 37 % 4000; k > 0; k--)
            ;
        pthread_kill(reader, SIGUSR1);
        pthread_kill(reader, SIGUSR2);
    }
    return arg;
}

int main(int argc, char **argv) {
    rounds = argc > 1 ? atoi(argv[1]) : 2000;
    signal(SIGUSR1, on);
    signal(SIGUSR2, on);
    reader = pthread_self();
    pthread_t t;
    pthread_create(&t, 0, sender, 0);
    int late = 0;
    for (int i = 1; i <= rounds; i++) {
        char *m = mmap(0, PAGES * 65536, PROT_READ | PROT_WRITE,
                       MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
        if (m == MAP_FAILED)
            return perror("mmap"), 2;
        came = 0;
        turn = i;
        if (i % 2)
            for (int k = i % 50; k > 0; k--)
                syscall(SYS_getppid);
        else
            for (int k = 0; k < PAGES; k++)
                m[k * 65536L] = 1;
        while (came != 3) {
            /* No call in here: some seconds even if the sender has to wait for a processor. */
            for (long k = 0; k < 300000000L && came != 3; k++)
                __asm__ volatile("pause");
            if (came != 3) {
                late++;
                printf("round %d: a signal did not come while computing (%d)\n", i, came);
                fflush(stdout);
                syscall(SYS_getppid);
            }
        }
        munmap(m, PAGES * 65536);
    }
    printf("%d late of %d\n", late, rounds);
    return late != 0;
}
