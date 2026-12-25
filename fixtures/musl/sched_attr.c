// sched_getattr/sched_setattr, and calls a container does not have: all answer with an errno.
#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <unistd.h>

struct attr {
    uint32_t size, policy;
    uint64_t flags;
    int32_t nice;
    uint32_t priority;
    uint64_t runtime, deadline, period;
    uint32_t util_min, util_max;
    uint64_t later;
};

static long err(long r) { return r == -1 ? -errno : r; }
static long get(struct attr *a, unsigned size) {
    memset(a, 0xaa, sizeof *a);
    return err(syscall(315, 0, a, size, 0));
}
static long set(struct attr *a) { return err(syscall(314, 0, a, 0)); }

int main(void) {
    struct attr a;
    long r = get(&a, sizeof a);
    printf("get %ld size %u policy %u nice %d prio %u\n", r, a.size, a.policy, a.nice, a.priority);
    r = get(&a, 48);
    printf("get48 %ld size %u beyond %#x\n", r, a.size, a.util_min);
    printf("small %ld flags %ld\n", get(&a, 40), err(syscall(315, 0, &a, 56, 1)));

    struct attr s = {.size = 48, .policy = 3, .nice = 5};
    r = set(&s);
    get(&a, 56);
    printf("batch %ld policy %u nice %d scheduler %ld getpriority %d\n", r, a.policy, a.nice,
           syscall(SYS_sched_getscheduler, 0), getpriority(PRIO_PROCESS, 0));
    s.nice = 0;
    printf("lower %ld\n", set(&s));
    s = (struct attr){.size = 48, .policy = 1, .priority = 10};
    printf("fifo %ld\n", set(&s));
    s = (struct attr){.size = 48, .policy = 4};
    printf("policy4 %ld\n", set(&s));
    s = (struct attr){.size = 40};
    r = set(&s);
    printf("short %ld size %u\n", r, s.size);
    s = (struct attr){.size = sizeof s, .policy = 3, .nice = 5, .later = 1};
    r = set(&s);
    printf("unknown %ld size %u\n", r, s.size);
    s.later = 0;
    s.size = sizeof s;
    printf("zeros %ld\n", set(&s));

    for (int nr = 444; nr <= 446; nr++)
        printf("landlock %ld\n", err(syscall(nr, 0, 0, 1)));
    printf("rseq %ld\n", err(syscall(334, 0, 0, 0, 0)));
    printf("unknown-call %ld\n", err(syscall(1000)));
    return 0;
}
