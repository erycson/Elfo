// manythreads N STACK_KB [arena]: N threads that wait at the same time, each with one page of its
// stack touched, and what the container is charged for them. `arena`: each also reserves a heap
// as glibc's malloc does (128 MB without access, cut to 64 MB, of which the start is opened).
// manythreads cycles N: N times create and join.
// manythreads tasks N: what `--pids-limit N` allows of threads and processes, and what
// /sys/fs/cgroup/pids.* say of it.
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <semaphore.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define HEAP (64UL << 20)
static sem_t up;
static pthread_mutex_t gate = PTHREAD_MUTEX_INITIALIZER;
static int arena, refused;

static void *nothing(void *a) { return a; }

static void *waits(void *a) {
    volatile char page[4096];
    page[0] = 1;
    if (arena) {
        char *p = mmap(0, 2 * HEAP, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
        if (p == MAP_FAILED) {
            __sync_fetch_and_add(&refused, 1);
        } else {
            char *h = (char *)(((uintptr_t)p + HEAP - 1) & ~(HEAP - 1));
            if (h != p) munmap(p, h - p);
            munmap(h + HEAP, p + HEAP - h);
            if (mprotect(h, 132 << 10, PROT_READ | PROT_WRITE)) __sync_fetch_and_add(&refused, 1);
            else h[0] = h[4096] = 1;
        }
    }
    sem_post(&up);
    pthread_mutex_lock(&gate);
    pthread_mutex_unlock(&gate);
    return a;
}

static long number(const char *file) {
    char t[64] = {0};
    FILE *f = fopen(file, "r");
    if (!f) return -1;
    if (!fgets(t, sizeof t, f)) t[0] = 0;
    fclose(f);
    return atol(strncmp(t, "max ", 4) ? t : t + 4);
}

#define PIDS(name) number("/sys/fs/cgroup/pids." name)

static void *sleeps(void *a) {
    sem_post(&up);
    pthread_mutex_lock(&gate);
    pthread_mutex_unlock(&gate);
    return a;
}

/* Threads that wait at the gate, until one is refused or there are `most`. */
static int fill(pthread_t *t, int most, int *error) {
    int made = 0;
    *error = 0;
    while (made < most && !(*error = pthread_create(&t[made], 0, sleeps, 0))) made++;
    for (int i = 0; i < made; i++) sem_wait(&up);
    return made;
}

static void empty(pthread_t *t, int made) {
    pthread_mutex_unlock(&gate);
    for (int i = 0; i < made; i++) pthread_join(t[i], 0);
}

static void *runs_again(void *program) {
    char *again[] = {program, "tasks", "0", 0};
    execv(program, again);
    _exit(3);
}

static int tasks(char *program, int limit) {
    pthread_t t[128];
    int e, ready[2];
    char c;
    if (!limit) {
        printf("after_exec=%ld\n", PIDS("current"));
        return 0;
    }
    sem_init(&up, 0, 0);
    printf("max=%ld start=%ld\n", PIDS("max"), PIDS("current"));
    pthread_mutex_lock(&gate);
    int made = fill(t, 100, &e);
    printf("threads=%d error=%s current=%ld\n", made, strerror(e), PIDS("current"));
    pid_t child = fork();
    if (!child) _exit(0);
    printf("fork=%s events=%ld\n", child < 0 ? strerror(errno) : "done", PIDS("events"));
    empty(t, made);
    printf("joined=%ld peak=%ld\n", PIDS("current"), PIDS("peak"));

    /* A process with its own threads takes of the same limit, and gives all back when killed. */
    if (pipe(ready)) return 1;
    child = fork();
    if (!child) {
        pthread_mutex_lock(&gate);
        fill(t, 5, &e);
        write(ready[1], "r", 1);
        for (;;) pause();
    }
    if (read(ready[0], &c, 1) != 1) return 1;
    printf("with_child=%ld\n", PIDS("current"));
    pthread_mutex_lock(&gate);
    made = fill(t, 100, &e);
    printf("threads=%d\n", made);
    empty(t, made);
    kill(child, SIGKILL);
    waitpid(child, 0, 0);
    printf("child_killed=%ld\n", PIDS("current"));

    /* `execve` from a thread leaves one. */
    fflush(stdout);
    pthread_mutex_lock(&gate);
    fill(t, 3, &e);
    pthread_t last;
    if (pthread_create(&last, 0, runs_again, program)) return 1;
    pthread_join(last, 0);
    return 1;
}

static long charged(void) {
    char t[64] = {0};
    FILE *f = fopen("/sys/fs/cgroup/memory.current", "r");
    if (!f) return 0;
    if (!fgets(t, sizeof t, f)) t[0] = 0;
    fclose(f);
    return atol(t) / 1024;
}

static double ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

int main(int argc, char **argv) {
    if (argc < 3) return 2;
    if (!strcmp(argv[1], "cycles")) {
        int n = atoi(argv[2]);
        double s = ms();
        for (int i = 0; i < n; i++) {
            pthread_t t;
            if (pthread_create(&t, 0, nothing, 0)) return 1;
            pthread_join(t, 0);
        }
        printf("cycles=%d ms=%.0f\n", n, ms() - s);
        return 0;
    }
    if (!strcmp(argv[1], "tasks")) return tasks(argv[0], atoi(argv[2]));
    if (!strcmp(argv[1], "map")) {
        /* So many mappings of 1 GiB, writable, each touched at both ends. */
        int n = atoi(argv[2]), ok = 0;
        for (int i = 0; i < n; i++) {
            size_t len = 1UL << 30;
            char *p = mmap(0, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if (p == MAP_FAILED) break;
            p[0] = p[len - 1] = 1;
            ok += p[0] + p[len - 1] + p[len / 2] == 2;
        }
        printf("mapped=%d\n", ok);
        return ok != n;
    }
    int n = atoi(argv[1]), made = 0, e = 0;
    arena = argc > 3;
    pthread_t *t = calloc(n, sizeof *t);
    pthread_attr_t a;
    pthread_attr_init(&a);
    pthread_attr_setstacksize(&a, (size_t)atoi(argv[2]) << 10);
    sem_init(&up, 0, 0);
    long before = charged();
    pthread_mutex_lock(&gate);
    double s = ms();
    for (; made < n; made++)
        if ((e = pthread_create(&t[made], &a, waits, 0))) break;
    for (int i = 0; i < made; i++) sem_wait(&up);
    double took = ms() - s;
    long after = charged();
    pthread_mutex_unlock(&gate);
    for (int i = 0; i < made; i++) pthread_join(t[i], 0);
    printf("threads=%d error=%s refused=%d kb_each=%ld ms=%.0f\n", made, e ? strerror(e) : "none", refused,
           made ? (after - before) / made : 0, took);
    return e != 0 || refused;
}
