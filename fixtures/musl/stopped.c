// A stopped process: none of its threads runs, and it can still be looked into, as on Linux,
// where nothing of it has to run for that.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PAGE 4096UL
#define LARGE (32UL << 20)

// mov eax, 7; ret
static const unsigned char SEVEN[] = {0xb8, 7, 0, 0, 0, 0xc3};
// mov eax, 39 (getpid); syscall; ret
static const unsigned char GETPID[] = {0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0xc3};

struct shared {
    volatile unsigned long counted, calls, forks;
    volatile int got, terms, ran, go;
};
static struct shared *s;
static unsigned char *code, *fresh, *large;
static int data[2];

static int call(unsigned char *c) { return ((int (*)(void))c)(); }
static long done(long r) { return r < 0 ? -errno : r; }

static long put(pid_t pid, const void *from, size_t n, void *to) {
    struct iovec l = {(void *)from, n}, r = {to, n};
    return done(process_vm_writev(pid, &l, 1, &r, 1, 0));
}
static long get(pid_t pid, void *into, size_t n, const void *from) {
    struct iovec l = {into, n}, r = {(void *)from, n};
    return done(process_vm_readv(pid, &l, 1, &r, 1, 0));
}

static void term(int n) { (void)n, s->terms++; }
static void *counts(void *x) {
    for (;;) s->counted++;
    return x;
}
static void *calls(void *x) {
    for (;;) free(malloc(100000)), s->calls += getppid() != 0;
    return x;
}
static void *reads(void *x) {
    char c;
    while (read(data[0], &c, 1) == 1) s->got++;
    return x;
}
static void *forks(void *x) {
    for (;;) {
        pid_t p = fork();
        if (!p) _exit(0);
        waitpid(p, 0, 0);
        s->forks++;
    }
    return x;
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}
// Until the value changes, five seconds at most.
static int moves(volatile unsigned long *v) {
    unsigned long before = *v;
    for (int i = 0; i < 5000 && *v == before; i++) usleep(1000);
    return *v != before;
}
static char state(pid_t pid) {
    char path[64], b[512] = {0};
    snprintf(path, sizeof path, "/proc/%d/stat", pid);
    int fd = open(path, O_RDONLY);
    read(fd, b, sizeof b - 1);
    close(fd);
    char *p = strrchr(b, ')');
    return p ? p[2] : '?';
}
static char state_in_status(pid_t pid) {
    char path[64], b[4096] = {0};
    snprintf(path, sizeof path, "/proc/%d/status", pid);
    int fd = open(path, O_RDONLY);
    read(fd, b, sizeof b - 1);
    close(fd);
    char *p = strstr(b, "State:\t");
    return p ? p[7] : '?';
}
static int maps(pid_t pid) {
    char path[64], b[4096];
    snprintf(path, sizeof path, "/proc/%d/maps", pid);
    int fd = open(path, O_RDONLY), n = 0, r;
    while (fd >= 0 && (r = read(fd, b, sizeof b)) > 0) n += r;
    close(fd);
    return n > 100;
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    alarm(100);
    s = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    int all = PROT_READ | PROT_WRITE | PROT_EXEC;
    code = mmap(0, PAGE, all, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    fresh = mmap(0, PAGE, all, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    large = mmap(0, LARGE, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    mprotect(large, LARGE, all);
    memcpy(code, SEVEN, sizeof SEVEN);
    pipe(data);

    pid_t child = fork();
    if (!child) {
        signal(SIGTERM, term);
        pthread_t t;
        pthread_create(&t, 0, counts, 0);
        pthread_create(&t, 0, calls, 0);
        pthread_create(&t, 0, reads, 0);
        s->ran = call(code);
        while (!s->go) usleep(1000);
        s->ran = (call(code) == getpid()) + 2 * (call(fresh) == getpid());
        // The thread that reads gets the byte once it has a processor.
        while (!s->got) usleep(1000);
        raise(SIGSTOP);
        s->ran = 99;
        for (;;) pause();
    }
    while (s->ran != 7) usleep(1000);
    usleep(50000);

    int status;
    kill(child, SIGSTOP);
    printf("stopped %d %d\n", waitpid(child, &status, WUNTRACED) == child, WSTOPSIG(status));
    printf("state %c %c", state(child), state_in_status(child));
    unsigned long c = s->counted, k = s->calls;
    write(data[1], "x", 1);
    usleep(200000);
    int left = 0;
    ioctl(data[0], FIONREAD, &left);
    printf(" moved %d %d read %d left %d\n", s->counted != c, s->calls != k, s->got, left);

    double t = now();
    unsigned char b[8] = {1, 1, 1, 1};
    printf("read never used %ld", get(child, b, 4, large + LARGE / 2));
    printf(" zero %d write %ld\n", !(b[0] | b[1] | b[2] | b[3]), put(child, "abcd", 4, large + PAGE));
    printf("write code run %ld fresh %ld\n", put(child, GETPID, sizeof GETPID, code),
           put(child, GETPID, sizeof GETPID, fresh));
    printf("maps %d at once %d\n", maps(child), now() - t < 1);

    // A signal waits, also one that would end it.
    kill(child, SIGTERM);
    usleep(100000);
    printf("signal waits %d\n", s->terms == 0);
    s->go = 1;
    kill(child, SIGCONT);
    printf("continued %d %d\n", waitpid(child, &status, WCONTINUED) == child, WIFCONTINUED(status));

    // It stops itself after it ran what was written.
    printf("itself %d %d ran %d terms %d got %d\n", waitpid(child, &status, WUNTRACED) == child,
           WSTOPSIG(status), s->ran, s->terms, s->got);
    c = s->counted;
    usleep(50000);
    printf("moved %d\n", s->counted != c);
    kill(child, SIGCONT);
    printf("goes on %d %d\n", moves(&s->counted), moves(&s->calls));
    waitpid(child, &status, WCONTINUED);

    // Many times, wherever its threads are.
    int good = 0;
    for (int i = 0; i < 100; i++) {
        kill(child, SIGSTOP);
        good += waitpid(child, &status, WUNTRACED) == child && WIFSTOPPED(status);
        c = s->counted, k = s->calls;
        good += get(child, b, 4, large) == 4;
        good += s->counted == c && s->calls == k;
        kill(child, SIGCONT);
        good += waitpid(child, &status, WCONTINUED) == child && WIFCONTINUED(status);
    }
    printf("rounds %d goes on %d %d\n", good, moves(&s->counted), moves(&s->calls));

    // One that would end it ends it once it goes on; SIGKILL at once.
    kill(child, SIGSTOP);
    waitpid(child, &status, WUNTRACED);
    kill(child, SIGHUP);
    usleep(100000);
    printf("still there %d", waitpid(child, &status, WNOHANG) == 0);
    kill(child, SIGCONT);
    waitpid(child, &status, 0);
    printf(" ended by %d\n", WTERMSIG(status));

    // While it forks.
    child = fork();
    if (!child) {
        pthread_t p;
        pthread_create(&p, 0, forks, 0);
        for (;;) s->counted++;
    }
    moves(&s->forks);
    good = 0;
    for (int i = 0; i < 30; i++) {
        kill(child, SIGSTOP);
        good += waitpid(child, &status, WUNTRACED) == child;
        kill(child, SIGCONT);
        good += waitpid(child, &status, WCONTINUED) == child;
        usleep(2000);
    }
    printf("forks %d goes on %d\n", good, moves(&s->forks));
    kill(child, SIGSTOP);
    waitpid(child, &status, WUNTRACED);
    kill(child, SIGKILL);
    waitpid(child, &status, 0);
    printf("killed %d\n", WTERMSIG(status));
    return 0;
}
