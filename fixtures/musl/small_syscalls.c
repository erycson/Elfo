// eventfd, timerfd, memfd, pidfd, splice, statx, close_range and neighbors.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static int errors;

static void check(const char *name, int ok) {
    printf("%s %s%s%s\n", name, ok ? "ok" : "FAILED", ok ? "" : ": ", ok ? "" : strerror(errno));
    fflush(stdout);
    errors += !ok;
}

static int ready(int fd, int ms) {
    struct pollfd p = {fd, POLLIN, 0};
    return poll(&p, 1, ms) == 1 && (p.revents & POLLIN);
}

int main(void) {
    uint64_t v = 0;
    int e = eventfd(2, EFD_NONBLOCK);
    check("eventfd", e >= 0 && ready(e, 0) && read(e, &v, 8) == 8 && v == 2);
    check("eventfd_empty", read(e, &v, 8) == -1 && errno == EAGAIN && !ready(e, 0));
    int s = eventfd(0, EFD_SEMAPHORE);
    v = 3;
    check("semaphore", write(s, &v, 8) == 8 && read(s, &v, 8) == 8 && v == 1 && ready(s, 0));

    // Between parent and child: the child wakes the parent.
    int w = eventfd(0, 0);
    pid_t f = fork();
    if (f == 0) {
        usleep(50000);
        uint64_t u = 7;
        _exit(write(w, &u, 8) != 8);
    }
    check("eventfd_fork", read(w, &v, 8) == 8 && v == 7);
    waitpid(f, 0, 0);

    int t = timerfd_create(CLOCK_MONOTONIC, 0);
    struct itimerspec its = {{0, 10000000}, {0, 10000000}}, current;
    check("timerfd_arm", t >= 0 && timerfd_settime(t, 0, &its, 0) == 0 && timerfd_gettime(t, &current) == 0 &&
                             current.it_interval.tv_nsec == 10000000);
    check("timerfd_read", read(t, &v, 8) == 8 && v >= 1);
    usleep(55000);
    check("timerfd_count", ready(t, 0) && read(t, &v, 8) == 8 && v >= 3);
    int ep = epoll_create1(0);
    struct epoll_event ev = {EPOLLIN, {.fd = t}}, out;
    check("timerfd_epoll", epoll_ctl(ep, EPOLL_CTL_ADD, t, &ev) == 0 && epoll_wait(ep, &out, 1, 1000) == 1 &&
                               out.data.fd == t);

    int m = memfd_create("test", MFD_ALLOW_SEALING);
    check("memfd", m >= 0 && write(m, "abcdef", 6) == 6 && ftruncate(m, 8192) == 0);
    char *p = mmap(0, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, m, 0);
    check("memfd_mmap", p != MAP_FAILED && !memcmp(p, "abcdef", 6));
    f = fork();
    if (f == 0) {
        p[0] = 'Z';
        _exit(0);
    }
    waitpid(f, 0, 0);
    char c = 0;
    check("memfd_fork", pread(m, &c, 1, 0) == 1 && c == 'Z');
    munmap(p, 8192);
    check("memfd_seal", fcntl(m, F_ADD_SEALS, F_SEAL_SHRINK | F_SEAL_WRITE) == 0 &&
                            ftruncate(m, 0) == -1 && errno == EPERM && write(m, "x", 1) == -1 && errno == EPERM &&
                            mmap(0, 4096, PROT_WRITE, MAP_SHARED, m, 0) == MAP_FAILED);

    f = fork();
    if (f == 0) {
        usleep(50000);
        _exit(5);
    }
    int pf = syscall(SYS_pidfd_open, f, 0);
    siginfo_t si = {0};
    check("pidfd", pf >= 0 && !ready(pf, 0) && ready(pf, 5000) &&
                       waitid(3 /* P_PIDFD */, pf, &si, WEXITED) == 0 && si.si_status == 5);

    int a[2], b[2];
    pipe(a);
    pipe(b);
    write(a[1], "pipe", 4);
    char buf[16] = {0};
    check("splice", splice(a[0], 0, b[1], 0, 16, 0) == 4 && read(b[0], buf, 16) == 4 && !strcmp(buf, "pipe"));

    unsigned char sx[256];
    check("statx", syscall(SYS_statx, AT_FDCWD, "/", 0, 0x7ff, sx) == 0 && (*(unsigned short *)(sx + 28) & 0170000) == 0040000);

    char source[] = "vm", dest[3] = {0};
    struct iovec l = {dest, 2}, r = {source, 2};
    check("process_vm", process_vm_readv(getpid(), &l, 1, &r, 1, 0) == 2 && !strcmp(dest, "vm"));
    check("mlock", mlock(source, 2) == 0);

    int high = fcntl(0, F_DUPFD, 600);
    check("high_fd", high == 600);
    check("close_range", syscall(SYS_close_range, 500, ~0u, 0) == 0 && fcntl(high, F_GETFD) == -1);
    return errors;
}
