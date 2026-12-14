/* Waits that nothing on the host can signal: data, room and end of file in pipes, eventfd and
 * FIFO, between processes. Each waiter is left long enough to be asleep before the other side
 * acts, so a lost wake-up shows as a hang or a wrong result. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/stat.h>
#include <sys/wait.h>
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
