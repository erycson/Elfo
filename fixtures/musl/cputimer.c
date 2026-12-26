/* What the CPU timers count: the time a program works, not the time it waits. ITIMER_PROF counts the
   program and the system, ITIMER_VIRTUAL only the program. */
#include <signal.h>
#include <stdio.h>
#include <sys/resource.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#define OK(c) do { if (!(c)) { printf("line %d: %s\n", __LINE__, #c); return 1; } } while (0)

static volatile sig_atomic_t prof, virt;
static void on(int s) { s == SIGPROF ? prof++ : virt++; }

static double at(clockid_t c) {
    struct timespec t;
    clock_gettime(c, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static double user(void) {
    struct rusage r;
    getrusage(RUSAGE_SELF, &r);
    return r.ru_utime.tv_sec + r.ru_utime.tv_usec / 1e6;
}

int main(void) {
    int p[2], q[2], s[2];
    OK(pipe(p) == 0 && pipe(q) == 0 && socketpair(AF_UNIX, SOCK_STREAM, 0, s) == 0);
    signal(SIGPROF, on);
    signal(SIGVTALRM, on);
    struct itimerval half = {{0, 0}, {0, 500000}}, off = {{0, 0}, {0, 0}};

    /* Three seconds of waits in steps, as an event loop does. */
    OK(setitimer(ITIMER_PROF, &half, 0) == 0);
    double start = at(CLOCK_MONOTONIC), cpu = at(CLOCK_PROCESS_CPUTIME_ID);
    while (at(CLOCK_MONOTONIC) - start < 3) {
        fd_set r;
        FD_ZERO(&r);
        FD_SET(p[0], &r);
        FD_SET(q[0], &r);
        FD_SET(s[0], &r);
        struct timeval t = {0, 200000};
        select(s[0] + 1, &r, 0, 0, &t);
    }
    cpu = at(CLOCK_PROCESS_CPUTIME_ID) - cpu;
    OK(prof == 0);
    printf("waited: %s\n", cpu < 0.3 ? "nearly free" : "charged");

    /* Work: it fires once half a second of it is done, and not much later. */
    cpu = at(CLOCK_PROCESS_CPUTIME_ID);
    OK(setitimer(ITIMER_PROF, &half, 0) == 0);
    while (!prof)
        ;
    cpu = at(CLOCK_PROCESS_CPUTIME_ID) - cpu;
    OK(cpu >= 0.48);
    printf("worked: %s\n", cpu < 1 ? "in time" : "late");

    /* Calls: the time in the system is not in ITIMER_VIRTUAL. */
    double u = user();
    OK(setitimer(ITIMER_VIRTUAL, &half, 0) == 0);
    char block[4096] = {0};
    while (!virt) {
        OK(write(p[1], block, sizeof block) == sizeof block);
        OK(read(p[0], block, sizeof block) == sizeof block);
    }
    OK(user() - u >= 0.45);
    OK(setitimer(ITIMER_VIRTUAL, &off, 0) == 0);
    printf("virtual: only the program\n");
    return 0;
}
