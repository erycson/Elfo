// Real-time policies: who may ask for them, what the thread, the others and /proc read back, and
// what threads, children and programs run by execve get. -EPERM and the like are printed as errno.
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define RESET 0x40000000

struct attr {
    uint32_t size, policy;
    uint64_t flags;
    int32_t nice;
    uint32_t priority;
    uint64_t runtime, deadline, period;
};

static long err(long r) { return r == -1 ? -errno : r; }
static long set(pid_t p, int policy, int priority) {
    return err(syscall(SYS_sched_setscheduler, p, policy, &priority));
}
static long param(pid_t p, int priority) {
    return err(syscall(SYS_sched_setparam, p, &priority));
}

// Policy, priority, and fields 18, 19, 40 and 41 of /proc/<path>/stat.
static void show(const char *what, pid_t p, const char *path) {
    int priority = -1;
    long policy = err(syscall(SYS_sched_getscheduler, p));
    syscall(SYS_sched_getparam, p, &priority);
    struct attr a = {0};
    syscall(SYS_sched_getattr, p, &a, sizeof a, 0);
    printf("%s: %#lx %d, attr %u %u %d %lu", what, policy, priority, a.policy, a.priority, a.nice,
           (unsigned long)a.flags);
    char name[64], text[2048], *at;
    snprintf(name, sizeof name, "/proc/%s/stat", path);
    FILE *f = fopen(name, "r");
    size_t n = f ? fread(text, 1, sizeof text - 1, f) : 0;
    text[n] = 0;
    if (f)
        fclose(f);
    printf(", stat");
    int i = 2;
    at = strrchr(text, ')');
    for (char *w = at ? strtok(at + 1, " ") : 0; w; w = strtok(0, " "))
        if (++i == 18 || i == 19 || i == 40 || i == 41)
            printf(" %s", w);
    snprintf(name, sizeof name, "/proc/%s/sched", path);
    printf(", sched");
    if ((f = fopen(name, "r"))) {
        while (fgets(text, sizeof text, f))
            if (!strncmp(text, "policy ", 7) || !strncmp(text, "prio ", 5))
                printf(" %d", atoi(strchr(text, ':') + 1));
        fclose(f);
    }
    printf("\n");
    fflush(stdout);
}

static void *thread(void *a) {
    char path[64];
    snprintf(path, sizeof path, "self/task/%ld", syscall(SYS_gettid));
    show("thread", 0, path);
    printf("thread rr %ld\n", set(0, SCHED_RR, 10));
    show("thread", 0, path);
    show("first", getpid(), "self");
    return a;
}

static void in_child(const char *what) {
    fflush(stdout);
    pid_t c = fork();
    if (!c) {
        show(what, 0, "self");
        exit(0);
    }
    waitpid(c, 0, 0);
}

static int limited(void) {
    printf("limit %ld", set(0, SCHED_FIFO, 51));
    printf(" %ld", set(0, SCHED_FIFO | RESET, 50));
    printf(" %ld", param(0, 51));
    printf(" %ld", set(0, SCHED_FIFO, 50));
    printf(" %ld", set(0, SCHED_RR | RESET, 20));
    // Down is always allowed, and so is leaving.
    printf(" %ld\n", set(0, SCHED_OTHER | RESET, 0));
    return 0;
}

int main(int argc, char **argv) {
    const char *mode = argc > 1 ? argv[1] : "";
    if (!strcmp(mode, "limited"))
        return limited();
    if (!strcmp(mode, "ran")) {
        show("execve", 0, "self");
        return 0;
    }
    if (strcmp(mode, "capable")) {
        printf("none %ld %ld %ld\n", set(0, SCHED_FIFO, 1), set(0, SCHED_RR, 1),
               set(0, SCHED_BATCH, 0));
        return 0;
    }
    printf("invalid %ld %ld %ld %ld\n", set(0, SCHED_FIFO, 100), set(0, SCHED_FIFO, 0),
           set(0, SCHED_OTHER, 1), param(0, 1));
    show("start", 0, "self");
    printf("fifo %ld\n", set(0, SCHED_FIFO, 50));
    show("fifo", 0, "self");
    printf("param %ld\n", param(0, 60));

    pthread_t t;
    pthread_create(&t, 0, thread, 0);
    pthread_join(t, 0);

    in_child("child");

    // Another process: read, changed, and the change seen there.
    int p[2], q[2];
    char c, path[16];
    pipe(p);
    pipe(q);
    fflush(stdout);
    pid_t child = fork();
    if (!child) {
        write(q[1], "x", 1);
        read(p[0], &c, 1);
        show("changed", 0, "self");
        exit(0);
    }
    read(q[0], &c, 1);
    snprintf(path, sizeof path, "%d", child);
    show("other", child, path);
    printf("set other %ld\n", set(child, SCHED_RR, 7));
    show("other", child, path);
    printf("back %ld\n", set(child, SCHED_OTHER, 0));
    printf("renice %d %d\n", setpriority(PRIO_PROCESS, child, -5), getpriority(PRIO_PROCESS, child));
    fflush(stdout);
    write(p[1], "x", 1);
    waitpid(child, 0, 0);
    printf("gone %ld %ld\n", set(child, SCHED_RR, 7), err(syscall(SYS_sched_getscheduler, child)));

    printf("reset %ld\n", set(0, SCHED_RR | RESET, 5));
    show("reset", 0, "self");
    in_child("reset child");
    printf("other %ld\n", set(0, SCHED_OTHER | RESET, 0));
    setpriority(PRIO_PROCESS, 0, -7);
    in_child("nice child");
    setpriority(PRIO_PROCESS, 0, 3);
    printf("fifo %ld\n", set(0, SCHED_FIFO, 99));
    fflush(stdout);
    execl("/proc/self/exe", argv[0], "ran", (char *)0);
    return 1;
}
