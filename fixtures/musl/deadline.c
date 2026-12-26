// SCHED_DEADLINE: what is accepted and reported, and the refusals (__sched_setscheduler,
// __checkparam_dl, sched_dl_overflow, sched_fork).
#define _GNU_SOURCE
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>

#include "procread.h"

#define DEADLINE 6
#define MS 1000000ull

struct attr {
    uint32_t size, policy;
    uint64_t flags;
    int32_t nice;
    uint32_t priority;
    uint64_t runtime, deadline, period;
};

static int set(int pid, uint64_t runtime, uint64_t deadline, uint64_t period, uint64_t flags) {
    struct attr a = {48, DEADLINE, flags, 0, 0, runtime, deadline, period};
    return syscall(SYS_sched_setattr, pid, &a, 0);
}

static struct attr get(int pid) {
    struct attr a;
    memset(&a, 0xaa, sizeof a);
    CHECK(syscall(SYS_sched_getattr, pid, &a, 48, 0) == 0);
    return a;
}

// Field `n` of /proc/self/stat.
static long field(int n) {
    const char *at = strrchr(read_of(0, 0, "stat"), ')') + 2;
    for (int i = 3; i < n; i++)
        at = strchr(at, ' ') + 1;
    return atol(at);
}

static pthread_barrier_t asked, counted;
static int taken, refused;

// A whole processor for this thread.
static void *whole(void *arg) {
    pthread_barrier_wait(&asked);
    if (set(0, 1000 * MS, 1000 * MS, 1000 * MS, 0) == 0)
        __atomic_add_fetch(&taken, 1, __ATOMIC_SEQ_CST);
    else if (errno == EBUSY)
        __atomic_add_fetch(&refused, 1, __ATOMIC_SEQ_CST);
    pthread_barrier_wait(&counted);
    pthread_barrier_wait(&counted);
    return arg;
}

int main(int argc, char **argv) {
    alarm(60);
    int capable = argc > 1 && !strcmp(argv[1], "capable");
    // The parameters are looked at before the privilege.
    CHECK(set(0, 1000, 30 * MS, 0, 0) == -1 && errno == EINVAL);
    CHECK(set(0, 20 * MS, 10 * MS, 0, 0) == -1 && errno == EINVAL);
    CHECK(set(0, MS, 30 * MS, 20 * MS, 0) == -1 && errno == EINVAL);
    CHECK(set(0, 10000, 50000, 0, 0) == -1 && errno == EINVAL);
    CHECK(set(0, MS, 5000 * MS, 0, 0) == -1 && errno == EINVAL);
    CHECK(set(0, 10 * MS, 0, 30 * MS, 0) == -1 && errno == EINVAL);
    struct sched_param none = {0};
    CHECK(syscall(SYS_sched_setscheduler, 0, DEADLINE, &none) == -1 && errno == EINVAL);
    if (!capable) {
        CHECK(set(0, 10 * MS, 30 * MS, 0, 0) == -1 && errno == EPERM);
        puts("end 0");
        return 0;
    }

    cpu_set_t all, one;
    CHECK(sched_getaffinity(0, sizeof all, &all) == 0);
    int first = 0;
    while (!CPU_ISSET(first, &all))
        first++;
    CPU_ZERO(&one);
    CPU_SET(first, &one);
    // Refused to a thread that may not run everywhere.
    if (CPU_COUNT(&all) > 1) {
        CHECK(sched_setaffinity(0, sizeof one, &one) == 0);
        CHECK(set(0, 10 * MS, 30 * MS, 0, 0) == -1 && errno == EPERM);
        CHECK(sched_setaffinity(0, sizeof all, &all) == 0);
    }

    CHECK(set(0, 10 * MS, 30 * MS, 0, 0) == 0);
    struct attr a = get(0);
    CHECK(a.policy == DEADLINE && a.priority == 0 && a.flags == 0 && a.nice == 0);
    CHECK(a.runtime == 10 * MS && a.deadline == 30 * MS && a.period == 30 * MS);
    CHECK(syscall(SYS_sched_getscheduler, 0) == DEADLINE);
    struct sched_param p = {-1};
    CHECK(syscall(SYS_sched_getparam, 0, &p) == 0 && p.sched_priority == 0);
    CHECK(field(18) == -101 && field(40) == 0 && field(41) == DEADLINE);
    struct timespec t = {-1, -1};
    CHECK(sched_rr_get_interval(0, &t) == 0 && t.tv_sec == 0 && t.tv_nsec == 0);
    CHECK(syscall(SYS_sched_setparam, 0, &none) == -1 && errno == EINVAL);
    if (CPU_COUNT(&all) > 1)
        CHECK(sched_setaffinity(0, sizeof one, &one) == -1 && errno == EBUSY);
    // It makes no other.
    CHECK(fork() == -1 && errno == EAGAIN);
    pthread_t other;
    CHECK(pthread_create(&other, 0, whole, 0) == EAGAIN);

    // With SCHED_FLAG_RESET_ON_FORK it does, and they start as normal ones.
    CHECK(set(0, 5 * MS, 20 * MS, 40 * MS, 1) == 0);
    a = get(0);
    CHECK(a.flags == 1 && a.runtime == 5 * MS && a.deadline == 20 * MS && a.period == 40 * MS);
    int go[2];
    CHECK(pipe(go) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(syscall(SYS_sched_getscheduler, 0) == SCHED_OTHER);
        // Its parent's, seen from here.
        struct attr b = get(getppid());
        CHECK(b.policy == DEADLINE && b.runtime == 5 * MS && b.deadline == 20 * MS);
        CHECK(b.period == 40 * MS && b.flags == 1);
        CHECK(set(0, MS, 10 * MS, 0, 0) == 0);
        CHECK(write(go[1], "x", 1) == 1);
        pause();
    }
    char c;
    CHECK(read(go[0], &c, 1) == 1);
    CHECK(get(child).policy == DEADLINE && get(child).runtime == MS);
    CHECK(kill(child, SIGKILL) == 0 && waitpid(child, 0, 0) == child);
    struct attr normal = {48, SCHED_OTHER, 0, 0, 0, 0, 0, 0};
    CHECK(syscall(SYS_sched_setattr, 0, &normal, 0) == 0);
    CHECK(get(0).policy == SCHED_OTHER && get(0).runtime == 0);

    // 95 % of each processor, and no more.
    int processors = CPU_COUNT(&all), threads = processors + 1;
    pthread_t *made = malloc(threads * sizeof *made);
    CHECK(pthread_barrier_init(&asked, 0, threads) == 0);
    CHECK(pthread_barrier_init(&counted, 0, threads + 1) == 0);
    for (int i = 0; i < threads; i++)
        CHECK(pthread_create(&made[i], 0, whole, 0) == 0);
    pthread_barrier_wait(&counted);
    int room = (int)((long long)((950000ull << 20) / 1000000) * processors >> 20);
    CHECK(taken == room && refused == threads - room);
    pthread_barrier_wait(&counted);
    for (int i = 0; i < threads; i++)
        CHECK(pthread_join(made[i], 0) == 0);
    // What the threads that ended had is free again.
    CHECK(set(0, 1000 * MS, 1000 * MS, 1000 * MS, 0) == (room ? 0 : -1));
    puts("end 0");
    return 0;
}
