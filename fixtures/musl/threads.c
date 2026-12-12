// Threads: creation, mutex, condition, TLS, detached, futex, per-thread signals, pipe with
// a blocked reader, fork and execve of a multi-threaded process, exit_group.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <pthread.h>
#include <semaphore.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHECK(c) do { if (!(c)) { printf("FAILED line %d: %s (errno %d)\n", __LINE__, #c, errno); \
    exit(1); } } while (0)
#define N 8

static pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
static long counter;
static int ready;
static __thread int local = 7;
static atomic_int signal_in;
static __thread int my_turn;

static void *sum(void *arg) {
    long n = (long)arg;
    CHECK(local == 7);
    local = (int)n;
    for (int i = 0; i < 20000; i++) {
        pthread_mutex_lock(&mutex);
        counter++;
        pthread_mutex_unlock(&mutex);
    }
    CHECK(local == (int)n);
    CHECK(syscall(SYS_gettid) != getpid());
    return (void *)(n * 10);
}

static void *wait_cond(void *arg) {
    (void)arg;
    pthread_mutex_lock(&mutex);
    while (!ready)
        pthread_cond_wait(&cond, &mutex);
    pthread_mutex_unlock(&mutex);
    return 0;
}

static sem_t semaphore;
static void *release(void *arg) {
    (void)arg;
    sem_post(&semaphore);
    return 0;
}

static int pipefd[2];
static void *read_pipe(void *arg) {
    char b[16];
    long n = read(pipefd[0], b, sizeof b);
    CHECK(n == 3 && !memcmp(b, "hi\n", 3));
    return arg;
}

static void handle(int s) {
    (void)s;
    my_turn = 1;
    atomic_store(&signal_in, (int)syscall(SYS_gettid));
}

static atomic_int target_tid, interrupted;
static void *read_until_signal(void *arg) {
    char b;
    atomic_store(&target_tid, (int)syscall(SYS_gettid));
    long n = read(pipefd[0], &b, 1);
    CHECK(n == -1 && errno == EINTR && my_turn);
    atomic_store(&interrupted, 1);
    return arg;
}

static void *forever(void *arg) {
    (void)arg;
    for (;;)
        pause();
}

static void *spin(void *arg) {
    volatile unsigned long x = 0;
    (void)arg;
    for (;;)
        x++;
}

static int count_tasks(void) {
    DIR *d = opendir("/proc/self/task");
    CHECK(d);
    int n = 0;
    struct dirent *e;
    while ((e = readdir(d)))
        n += e->d_name[0] != '.';
    closedir(d);
    return n;
}

static long ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void step(const char *s) {
    printf("%s ok\n", s);
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (argc > 1 && !strcmp(argv[1], "after-exec")) {
        CHECK(count_tasks() == 1);
        CHECK(syscall(SYS_gettid) == getpid());
        step("execve");
        return 0;
    }
    pthread_t t[N];
    for (long i = 0; i < N; i++)
        CHECK(!pthread_create(&t[i], 0, sum, (void *)i));
    for (long i = 0; i < N; i++) {
        void *r;
        CHECK(!pthread_join(t[i], &r) && r == (void *)(i * 10));
    }
    CHECK(counter == N * 20000 && local == 7);
    step("mutex");

    for (int i = 0; i < N; i++)
        CHECK(!pthread_create(&t[i], 0, wait_cond, 0));
    usleep(20000);
    CHECK(count_tasks() == N + 1);
    pthread_mutex_lock(&mutex);
    ready = 1;
    pthread_cond_broadcast(&cond);
    pthread_mutex_unlock(&mutex);
    for (int i = 0; i < N; i++)
        CHECK(!pthread_join(t[i], 0));
    step("cond");

    /* detached: the stack is torn down by the thread itself */
    pthread_attr_t a;
    pthread_attr_init(&a);
    pthread_attr_setdetachstate(&a, PTHREAD_CREATE_DETACHED);
    CHECK(!sem_init(&semaphore, 0, 0));
    for (int i = 0; i < 200; i++) {
        pthread_t d;
        CHECK(!pthread_create(&d, &a, release, 0));
        CHECK(!sem_wait(&semaphore));
    }
    step("detached");

    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_nsec += 50000000;
    if (deadline.tv_nsec >= 1000000000) {
        deadline.tv_nsec -= 1000000000;
        deadline.tv_sec++;
    }
    long before = ms();
    CHECK(sem_timedwait(&semaphore, &deadline) == -1 && errno == ETIMEDOUT);
    CHECK(ms() - before >= 40);
    step("deadline");

    CHECK(!pipe(pipefd));
    CHECK(!pthread_create(&t[0], 0, read_pipe, 0));
    usleep(20000);
    /* with a reader blocked, the rest of the process keeps using descriptors */
    CHECK(write(pipefd[1], "hi\n", 3) == 3);
    CHECK(!pthread_join(t[0], 0));
    step("pipe");

    struct sigaction sa = {0};
    sa.sa_handler = handle;
    sigaction(SIGUSR1, &sa, 0);
    CHECK(!pthread_create(&t[0], 0, read_until_signal, 0));
    usleep(20000);
    CHECK(!pthread_kill(t[0], SIGUSR1));
    CHECK(!pthread_join(t[0], 0));
    CHECK(interrupted && atomic_load(&signal_in) == target_tid && !my_turn);
    step("tgkill");

    /* fork with other threads alive: the child has only its own */
    for (int i = 0; i < 3; i++)
        CHECK(!pthread_create(&t[i], 0, i ? forever : spin, 0));
    for (int i = 0; i < 20; i++) {
        pid_t p = fork();
        CHECK(p >= 0);
        if (!p) {
            if (count_tasks() != 1 || syscall(SYS_gettid) != getpid())
                _exit(2);
            pthread_t f;
            if (pthread_create(&f, 0, sum, (void *)1) || pthread_join(f, 0))
                _exit(3);
            _exit(0);
        }
        int st;
        CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st) && !WEXITSTATUS(st));
    }
    step("fork");

    pid_t p = fork();
    CHECK(p >= 0);
    if (!p) {
        pthread_t f;
        pthread_create(&f, 0, spin, 0);
        pthread_create(&f, 0, forever, 0);
        usleep(10000);
        execl(argv[0], argv[0], "after-exec", (char *)0);
        _exit(9);
    }
    int st;
    CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st) && !WEXITSTATUS(st));

    /* exit_group with threads running and sleeping */
    step("end");
    return 0;
}
