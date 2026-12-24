/* Waits that nothing on the host can signal: data, room and end of file in pipes, eventfd and
 * FIFO, between processes. Each waiter is left long enough to be asleep before the other side
 * acts, so a lost wake-up shows as a hang or a wrong result. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <semaphore.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHECK(c, name)                                  \
    do {                                                \
        if (c) puts(name " ok");                        \
        else printf(name " FAILED (line %d)\n", __LINE__); \
        fflush(stdout);                                 \
    } while (0)

static void later(void) { usleep(200000); }

static int child(void) {
    pid_t p = fork();
    if (p < 0) exit(1);
    return p == 0;
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

/* Semaphores in a file two processes map, each at its own address. */
static void semaphores(void) {
    enum { TRIPS = 400 };
    int fd = open("/tmp/bell.sem", O_RDWR | O_CREAT | O_TRUNC, 0600);
    if (fd < 0 || ftruncate(fd, 4096)) exit(1);
    sem_t *s = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (s == MAP_FAILED || sem_init(s, 1, 0) || sem_init(s + 1, 1, 0)) exit(1);
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    t.tv_nsec += 50000000;
    if (t.tv_nsec >= 1000000000) t.tv_nsec -= 1000000000, t.tv_sec++;
    if (child()) {
        sem_t *o = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (o == MAP_FAILED || o == s) _exit(1);
        for (int i = 0; i <= TRIPS; i++) {
            while (sem_wait(o)) if (errno != EINTR) _exit(1);
            if (i == 0) later();
            if (sem_post(o + 1)) _exit(1);
        }
        _exit(0);
    }
    double from = now();
    CHECK(sem_timedwait(s + 1, &t) == -1 && errno == ETIMEDOUT && now() - from < 5000, "sem_timeout");
    int done = 0, quick = 0;
    for (; done <= TRIPS; done++) {
        from = now();
        if (sem_post(s) || sem_wait(s + 1)) break;
        quick += now() - from < 0.4;
    }
    int st = 1;
    wait(&st);
    CHECK(done == TRIPS + 1 && st == 0, "sem_trips");
    /* Woken by the other side, not by a timer. */
    CHECK(quick > TRIPS / 2, "sem_quick");
    unlink("/tmp/bell.sem");
}

static int locked(int fd, int kind, int on) {
    struct flock f = {.l_type = on ? F_WRLCK : F_UNLCK, .l_whence = SEEK_SET, .l_len = 1};
    return kind ? flock(fd, on ? LOCK_EX : LOCK_UN) : fcntl(fd, F_SETLKW, &f);
}

/* A file lock another process releases (kind 0: fcntl, 1: flock) while this one waits. */
static void handoffs(int kind) {
    enum { TIMES = 60 };
    int fd = open("/tmp/bell.lock", O_RDWR | O_CREAT, 0600), a[2], b[2];
    double *at = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    char c = 0;
    if (fd < 0 || at == MAP_FAILED || pipe(a) || pipe(b)) exit(1);
    if (child()) {
        int mine = open("/tmp/bell.lock", O_RDWR);
        for (int i = 0; i < TIMES; i++) {
            if (locked(mine, kind, 1) || write(a[1], &c, 1) != 1) _exit(1);
            usleep(5000);
            *at = now();
            if (i % 2 ? locked(mine, kind, 0) : close(mine)) _exit(1);
            if (i % 2 == 0) mine = open("/tmp/bell.lock", O_RDWR);
            if (read(b[0], &c, 1) != 1) _exit(1);
        }
        _exit(0);
    }
    int i = 0, quick = 0;
    for (; i < TIMES; i++) {
        if (read(a[0], &c, 1) != 1 || locked(fd, kind, 1)) break;
        quick += now() - *at < 0.4;
        if (locked(fd, kind, 0) || write(b[1], &c, 1) != 1) break;
    }
    int st = 1;
    wait(&st);
    CHECK(i == TIMES && st == 0, "lock_handoffs");
    CHECK(quick > TIMES * 3 / 4, "lock_quick");
    close(fd);
    unlink("/tmp/bell.lock");
}

int main(void) {
    alarm(60);
    int a[2];
    char c = 0;

    /* blocking read */
    if (pipe(a)) return 1;
    if (child()) { later(); _exit(write(a[1], "r", 1) != 1); }
    CHECK(read(a[0], &c, 1) == 1 && c == 'r', "read");
    wait(0);

    /* poll, then end of file when the writer closes and stays alive */
    int b[2];
    if (pipe(b)) return 1;
    if (child()) { later(); if (write(b[1], "p", 1) != 1) _exit(1); later(); close(b[1]); later(); _exit(0); }
    close(b[1]);
    struct pollfd w = {.fd = b[0], .events = POLLIN};
    CHECK(poll(&w, 1, 10000) == 1 && read(b[0], &c, 1) == 1 && c == 'p', "poll");
    CHECK(poll(&w, 1, 10000) == 1 && read(b[0], &c, 1) == 0, "eof");
    wait(0);

    /* epoll over a pipe and an eventfd */
    int d[2];
    if (pipe(d)) return 1;
    int e = eventfd(0, 0), ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN, .data.fd = d[0]}, got;
    epoll_ctl(ep, EPOLL_CTL_ADD, d[0], &ev);
    ev.data.fd = e;
    epoll_ctl(ep, EPOLL_CTL_ADD, e, &ev);
    uint64_t v = 7;
    if (child()) { later(); if (write(e, &v, 8) != 8) _exit(1); later(); _exit(write(d[1], "e", 1) != 1); }
    v = 0;
    CHECK(epoll_wait(ep, &got, 1, 10000) == 1 && got.data.fd == e && read(e, &v, 8) == 8 && v == 7, "epoll_eventfd");
    CHECK(epoll_wait(ep, &got, 1, 10000) == 1 && got.data.fd == d[0] && read(d[0], &c, 1) == 1 && c == 'e', "epoll_pipe");
    wait(0);

    /* a writer waiting for room */
    int f[2];
    if (pipe(f)) return 1;
    fcntl(f[1], F_SETFL, O_NONBLOCK);
    static char block[4096];
    long filled = 0, n;
    while ((n = write(f[1], block, sizeof block)) > 0) filled += n;
    CHECK(n == -1 && errno == EAGAIN, "nonblock");
    fcntl(f[1], F_SETFL, 0);
    if (child()) {
        later();
        for (long left = filled; left > 0; left -= n)
            if ((n = read(f[0], block, sizeof block)) <= 0) _exit(1);
        _exit(0);
    }
    CHECK(filled > 0 && write(f[1], block, sizeof block) == sizeof block, "room");
    wait(0);

    /* FIFO opened by name */
    mkdir("/tmp", 0777);
    unlink("/tmp/bell.fifo");
    if (mkfifo("/tmp/bell.fifo", 0600)) return 1;
    if (child()) {
        int out = open("/tmp/bell.fifo", O_WRONLY);
        later();
        _exit(write(out, "f", 1) != 1);
    }
    int in = open("/tmp/bell.fifo", O_RDONLY);
    CHECK(read(in, &c, 1) == 1 && c == 'f', "fifo");
    wait(0);
    unlink("/tmp/bell.fifo");

    semaphores();
    handoffs(0);
    handoffs(1);

    /* many round trips, each side answering at once or late */
    int g[2], h[2];
    if (pipe(g) || pipe(h)) return 1;
    if (child()) {
        for (int i = 0; i < 2000; i++) {
            struct pollfd p = {.fd = g[0], .events = POLLIN};
            if (poll(&p, 1, 10000) != 1 || read(g[0], &c, 1) != 1) _exit(1);
            if (i % 100 == 0) usleep(2000);
            if (write(h[1], &c, 1) != 1) _exit(1);
        }
        _exit(0);
    }
    int i = 0;
    for (; i < 2000; i++) {
        c = (char)i;
        struct pollfd p = {.fd = h[0], .events = POLLIN};
        char back = 0;
        if (write(g[1], &c, 1) != 1 || poll(&p, 1, 10000) != 1 || read(h[0], &back, 1) != 1 || back != c) break;
    }
    int st = 1;
    wait(&st);
    CHECK(i == 2000 && st == 0, "round_trips");
    return 0;
}
