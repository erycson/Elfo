// Dies of SIGSEGV in a thread that is not the first, with others in system calls and mapping memory.
#include <poll.h>
#include <pthread.h>
#include <sys/mman.h>
#include <unistd.h>

static int ends[2];

static void *reads(void *arg) {
    char c;
    read(ends[0], &c, 1);
    return arg;
}

static void *polls(void *arg) {
    poll(0, 0, -1);
    return arg;
}

static void *maps(void *arg) {
    for (;;) {
        void *m = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        munmap(m, 1 << 20);
    }
    return arg;
}

static void *faults(void *arg) {
    usleep(50000);
    *(volatile int *)16 = 1;
    return arg;
}

int main(void) {
    pthread_t t;
    pipe(ends);
    for (int i = 0; i < 4; i++) {
        pthread_create(&t, 0, reads, 0);
        pthread_create(&t, 0, polls, 0);
        pthread_create(&t, 0, maps, 0);
    }
    pthread_create(&t, 0, faults, 0);
    pause();
    return 0;
}
