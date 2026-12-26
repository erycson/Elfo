// The scheduling calls aimed at another process: what they give and set, and what they refuse to
// a process of another user (kernel/sched/syscalls.c, kernel/sys.c).
#define _GNU_SOURCE
#include <sched.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>

#include "procread.h"

static int go[2], done[2], then[2];
// With CAP_SYS_NICE, and without it, which Docker leaves out.
static int capable, mark;

static void tell(int fd) { CHECK(write(fd, "x", 1) == 1); }
static void hear(int fd) { char c; CHECK(read(fd, &c, 1) == 1); }

static long interval(int pid) {
    struct timespec t = {-1, -1};
    CHECK(sched_rr_get_interval(pid, &t) == 0 && t.tv_sec == 0);
    return t.tv_nsec;
}

static int scheduler(int pid, int policy, int priority) {
    struct sched_param p = {priority};
    return syscall(SYS_sched_setscheduler, pid, policy, &p);
}

// A process of the least priority on a processor that another keeps busy still answers about
// itself at once, as the kernel answers for it on Linux. The caller gives the run one processor.
static int busy(void) {
    // For the caller to restrict the run before it starts anything.
    CHECK(sleep(1) == 0);
    cpu_set_t all;
    CHECK(sched_getaffinity(0, sizeof all, &all) == 0 && CPU_COUNT(&all) == 1);
    CHECK(pipe(go) == 0);
    pid_t other = fork();
    CHECK(other >= 0);
    if (other == 0) {
        hear(go[0]);
        _exit(0);
    }
    pid_t spinner = fork();
    CHECK(spinner >= 0);
    if (spinner == 0) {
        alarm(60);
        for (volatile int i = 0;; i++) {
        }
    }
    CHECK(setpriority(PRIO_PROCESS, other, 19) == 0);
    for (int i = 0; i < 5; i++) {
        cpu_set_t set;
        CHECK(getpriority(PRIO_PROCESS, other) == 19);
        CHECK(sched_getaffinity(other, sizeof set, &set) == 0 && CPU_COUNT(&set) == 1);
    }
    CHECK(kill(spinner, SIGKILL) == 0 && waitpid(spinner, NULL, 0) == spinner);
    tell(go[1]);
    int status;
    CHECK(waitpid(other, &status, 0) == other && status == 0);
    puts("end 0");
    return 0;
}

int main(int argc, char **argv) {
    alarm(60);
    if (argc > 1 && !strcmp(argv[1], "busy"))
        return busy();
    capable = argc > 1 && !strcmp(argv[1], "capable");
    mark = capable ? SCHED_RR : SCHED_BATCH;
    cpu_set_t all;
    CHECK(sched_getaffinity(0, sizeof all, &all) == 0);
    int first = 0;
    while (!CPU_ISSET(first, &all))
        first++;
    CHECK(pipe(go) == 0 && pipe(done) == 0 && pipe(then) == 0);
    pid_t other = fork();
    CHECK(other >= 0);
    if (other == 0) {
        tell(done[1]);
        hear(go[0]);
        cpu_set_t mine;
        CHECK(sched_getaffinity(0, sizeof mine, &mine) == 0);
        CHECK(CPU_COUNT(&mine) == 1 && CPU_ISSET(first, &mine));
        CHECK(getpriority(PRIO_PROCESS, 0) == 7);
        CHECK(syscall(SYS_sched_getscheduler, 0) == mark);
        tell(done[1]);
        hear(go[0]);
        _exit(0);
    }
    hear(done[0]);

    cpu_set_t set;
    CHECK(sched_getaffinity(other, sizeof set, &set) == 0 && CPU_EQUAL(&set, &all));
    CPU_ZERO(&set);
    CHECK(sched_setaffinity(other, sizeof set, &set) == -1 && errno == EINVAL);
    CPU_SET(first, &set);
    CHECK(sched_setaffinity(other, sizeof set, &set) == 0);
    CPU_ZERO(&set);
    CHECK(sched_getaffinity(other, sizeof set, &set) == 0 && CPU_COUNT(&set) == 1);
    CHECK(sched_getaffinity(0, sizeof set, &set) == 0 && CPU_EQUAL(&set, &all));

    // A normal task has the slice of the fair scheduler; SCHED_RR its round; SCHED_FIFO none.
    long fair = interval(other);
    CHECK(fair >= 0 && fair <= 3000000 && fair == interval(0));
    if (capable) {
        CHECK(scheduler(other, SCHED_RR, 10) == 0 && interval(other) == 100000000);
        CHECK(scheduler(0, SCHED_FIFO, 1) == 0 && interval(0) == 0);
        CHECK(scheduler(0, SCHED_OTHER, 0) == 0);
    } else {
        CHECK(scheduler(other, SCHED_RR, 10) == -1 && errno == EPERM);
        CHECK(scheduler(other, SCHED_BATCH, 0) == 0);
    }

    // Its group and its user name it too; of several, getpriority gives the most favourable.
    CHECK(setpgid(other, other) == 0);
    CHECK(setpriority(PRIO_PGRP, other, 7) == 0);
    CHECK(getpriority(PRIO_PROCESS, other) == 7 && getpriority(PRIO_PGRP, other) == 7);
    CHECK(getpriority(PRIO_PROCESS, 0) == 0 && getpriority(PRIO_USER, 0) == 0);
    errno = 0;
    CHECK(getpriority(PRIO_USER, 4242) == -1 && errno == ESRCH);
    CHECK(setpriority(PRIO_USER, 4242, 1) == -1 && errno == ESRCH);
    CHECK(setpriority(PRIO_PGRP, 4242, 1) == -1 && errno == ESRCH);
    CHECK(syscall(SYS_setpriority, 3, 0, 0) == -1 && errno == EINVAL);
    CHECK(syscall(SYS_getpriority, 3, 0) == -1 && errno == EINVAL);
    tell(go[1]);
    hear(done[0]);

    // No such process.
    struct timespec t;
    CHECK(sched_getaffinity(99999, sizeof set, &set) == -1 && errno == ESRCH);
    CHECK(sched_setaffinity(99999, sizeof all, &all) == -1 && errno == ESRCH);
    CHECK(sched_rr_get_interval(99999, &t) == -1 && errno == ESRCH);
    CHECK(sched_rr_get_interval(-1, &t) == -1 && errno == EINVAL);
    CHECK(scheduler(99999, SCHED_OTHER, 0) == -1 && errno == ESRCH);
    errno = 0;
    CHECK(getpriority(PRIO_PROCESS, 99999) == -1 && errno == ESRCH);
    CHECK(setpriority(PRIO_PROCESS, 99999, 1) == -1 && errno == ESRCH);

    pid_t stranger = fork();
    CHECK(stranger >= 0);
    if (stranger == 0) {
        CHECK(setuid(1000) == 0);
        cpu_set_t seen;
        CHECK(sched_getaffinity(other, sizeof seen, &seen) == 0 && CPU_COUNT(&seen) == 1);
        CHECK(getpriority(PRIO_PROCESS, other) == 7);
        CHECK(syscall(SYS_sched_getscheduler, other) == mark);
        CHECK(interval(other) == (capable ? 100000000 : fair));
        CHECK(sched_setaffinity(other, sizeof all, &all) == -1 && errno == EPERM);
        CHECK(setpriority(PRIO_PROCESS, other, 10) == -1 && errno == EPERM);
        CHECK(setpriority(PRIO_PGRP, other, 10) == -1 && errno == EPERM);
        CHECK(scheduler(other, SCHED_OTHER, 0) == -1 && errno == EPERM);
        if (!capable)
            CHECK(setpriority(PRIO_PROCESS, 0, 3) == 0);
        tell(done[1]);
        hear(then[0]);
        CHECK(getpriority(PRIO_PROCESS, 0) == 3);
        // RLIMIT_NICE of 0 lets it go down only.
        CHECK(setpriority(PRIO_USER, 0, 2) == -1 && errno == EACCES);
        CHECK(setpriority(PRIO_USER, 0, 4) == 0 && getpriority(PRIO_USER, 0) == 4);
        _exit(0);
    }
    hear(done[0]);
    // Root of another user needs the capability too.
    if (capable)
        CHECK(setpriority(PRIO_USER, 1000, 3) == 0);
    else
        CHECK(setpriority(PRIO_USER, 1000, 3) == -1 && errno == EPERM);
    CHECK(getpriority(PRIO_USER, 1000) == 3);
    CHECK(getpriority(PRIO_PROCESS, stranger) == 3 && getpriority(PRIO_PROCESS, 0) == 0);
    tell(then[1]);
    int status;
    CHECK(waitpid(stranger, &status, 0) == stranger && status == 0);
    tell(go[1]);
    CHECK(waitpid(other, &status, 0) == other && status == 0);
    puts("end 0");
    return 0;
}
