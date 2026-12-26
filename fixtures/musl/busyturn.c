// Round trips of one byte between two processes over pipes, and sleeps of 1 ms, each on a
// processor that a busy one wants too: who waits runs as soon as what it waits for is there.
#define _GNU_SOURCE
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static long ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

// Only on the last processor but `before` of those there are.
static void pin(int before) {
    static cpu_set_t all;
    if (!CPU_COUNT(&all)) sched_getaffinity(0, sizeof all, &all);
    cpu_set_t one;
    CPU_ZERO(&one);
    for (int cpu = CPU_SETSIZE; cpu--;)
        if (CPU_ISSET(cpu, &all) && !before--) CPU_SET(cpu, &one);
    if (sched_setaffinity(0, sizeof one, &one)) _exit(1);
}

int main(void) {
    pid_t busy[2], other;
    pin(0);
    for (int i = 0; i < 2; i++)
        if (!(busy[i] = fork())) {
            pin(i);
            for (long end = ms() + 30000; ms() < end;) {
            }
            _exit(0);
        }
    int there[2], back[2];
    if (pipe(there) || pipe(back)) return 1;
    char b = 0;
    if (!(other = fork())) {
        pin(1);
        close(there[1]);
        while (read(there[0], &b, 1) == 1) write(back[1], &b, 1);
        _exit(0);
    }
    int read_trips = 0, poll_trips = 0, naps = 0;
    for (long end = ms() + 2000; ms() < end; read_trips++)
        if (write(there[1], &b, 1) != 1 || read(back[0], &b, 1) != 1) return 1;
    for (long end = ms() + 2000; ms() < end; poll_trips++) {
        struct pollfd p = {back[0], POLLIN, 0};
        if (write(there[1], &b, 1) != 1 || poll(&p, 1, -1) != 1 || read(back[0], &b, 1) != 1) return 1;
    }
    for (long end = ms() + 2000; ms() < end; naps++) usleep(1000);
    for (int i = 0; i < 2; i++) kill(busy[i], SIGKILL);
    close(there[1]);
    while (wait(NULL) > 0) {
    }
    printf("read=%d poll=%d naps=%d\n", read_trips, poll_trips, naps);
    return 0;
}
