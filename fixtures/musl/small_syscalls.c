// eventfd, timerfd, memfd, pidfd, splice, statx, close_range and neighbors.
#define _GNU_SOURCE
#include <pthread.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/aio_abi.h>
#include <poll.h>
#include <sched.h>
#include <sys/prctl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/auxv.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static int errors;
static volatile sig_atomic_t sigio;

// Waits in another thread for a completion that has not arrived yet.
static void *collect(void *ctx) {
    struct io_event one;
    long n = syscall(SYS_io_getevents, *(aio_context_t *)ctx, 1, 1, &one, 0);
    return (void *)(long)(n == 1 && one.data == 7);
}

static void on_sigio(int s) {
    (void)s;
    sigio++;
}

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
    // setfsuid and setfsgid answer the previous id, also when they change nothing.
    check("fsuid", syscall(SYS_setfsuid, 7) == 0 && syscall(SYS_setfsuid, -1) == 7 &&
                       syscall(SYS_setfsuid, 0) == 7 && syscall(SYS_setfsgid, -1) == 0);
    // The raw calls: musl's wrappers answer ENOSYS by themselves.
    struct sched_param none = {0}, some = {1};
    check("sched", syscall(SYS_sched_setscheduler, 0, SCHED_BATCH, &none) == 0 &&
                       syscall(SYS_sched_getscheduler, 0) == SCHED_BATCH &&
                       syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &some) == -1 && errno == EPERM &&
                       syscall(SYS_sched_get_priority_max, SCHED_RR) == 99 &&
                       syscall(SYS_sched_getparam, 0, &some) == 0 && some.sched_priority == 0 &&
                       syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &none) == 0);
    unsigned char resident = 0;
    check("mincore", syscall(SYS_mincore, (long)source & ~4095L, 4096, &resident) == 0 && (resident & 1) &&
                         syscall(SYS_mincore, 0, 4096, &resident) == -1 && errno == ENOMEM);
    errno = 0;
    check("auxv", getauxval(AT_SECURE) == 0 && getauxval(AT_EUID) == geteuid() && errno == 0);
    long secs = 0;
    check("time", syscall(SYS_time, &secs) == secs && secs > 1000000000);
    void *head = 0;
    size_t size = 0;
    check("robust_list", syscall(SYS_get_robust_list, 0, &head, &size) == 0 && size == 24);
    check("fadvise", syscall(SYS_fadvise64, open("/dev/null", O_RDONLY), 0L, 0L, 2) == 0 &&
                         syscall(SYS_fadvise64, 999, 0L, 0L, 2) == -1 && errno == EBADF);
    // setfsuid turned it off, as every change of the ids files are accessed with.
    check("dumpable", prctl(PR_GET_DUMPABLE) == 0 && prctl(PR_SET_DUMPABLE, 1) == 0 && prctl(PR_GET_DUMPABLE) == 1);
    // Native AIO: write then read back through a context, woken by an eventfd.
    aio_context_t ctx = 0;
    int mf = memfd_create("aio", 0), aio_fd = eventfd(0, 0);
    char data[4] = "aio", back[4] = {0};
    struct iocb w1 = {.aio_data = 1, .aio_lio_opcode = IOCB_CMD_PWRITE, .aio_fildes = mf,
                      .aio_buf = (uint64_t)data, .aio_nbytes = 4};
    struct iocb r1 = {.aio_data = 2, .aio_lio_opcode = IOCB_CMD_PREAD, .aio_fildes = mf,
                      .aio_buf = (uint64_t)back, .aio_nbytes = 4, .aio_flags = IOCB_FLAG_RESFD, .aio_resfd = aio_fd};
    struct iocb *list[] = {&w1, &r1};
    struct io_event done[2];
    uint64_t signalled = 0;
    check("aio", syscall(SYS_io_setup, 4, &ctx) == 0 && syscall(SYS_io_submit, ctx, 2, list) == 2 &&
                     read(aio_fd, &signalled, 8) == 8 && signalled == 1 &&
                     syscall(SYS_io_getevents, ctx, 2, 2, done, 0) == 2 && done[0].data == 1 && done[0].res == 4 &&
                     done[1].data == 2 && done[1].res == 4 && !strcmp(back, "aio") &&
                     syscall(SYS_io_destroy, ctx) == 0);
    // A completion submitted later wakes the thread that waits for it; with none, the time runs out.
    ctx = 0;
    struct iocb n1 = {.aio_data = 7, .aio_lio_opcode = IOCB_CMD_NOOP, .aio_fildes = mf};
    struct iocb *late[] = {&n1};
    struct timespec soon = {0, 30 * 1000 * 1000};
    pthread_t waiter;
    void *woken = 0;
    check("aio_wait", syscall(SYS_io_setup, 4, &ctx) == 0 &&
                          syscall(SYS_io_getevents, ctx, 1, 1, done, &soon) == 0 &&
                          pthread_create(&waiter, 0, collect, &ctx) == 0 && usleep(50000) == 0 &&
                          syscall(SYS_io_submit, ctx, 1, late) == 1 && pthread_join(waiter, &woken) == 0 &&
                          woken && syscall(SYS_io_destroy, ctx) == 0);
    // Vectored I/O at an offset (and, with -1, at the current position).
    int vf = memfd_create("vec", 0);
    char ab[2] = {'a', 'b'}, cd[2] = {'c', 'd'}, got[5] = {0};
    struct iovec two[2] = {{ab, 2}, {cd, 2}}, one = {got, 4};
    check("pwritev", syscall(SYS_pwritev, vf, two, 2, 1L, 0L) == 4 &&
                         syscall(SYS_pwritev2, vf, two, 1, -1L, 0L, 2) == 2 &&
                         syscall(SYS_preadv, vf, &one, 1, 1L, 0L) == 4 && !strcmp(got, "bbcd") &&
                         syscall(SYS_preadv2, vf, &one, 1, -1L, 0L, 0) == 3 && !memcmp(got, "bcd", 3));
    // A vector on a pipe is one write and one read: it takes what is there and does not wait for
    // more once the first block is full.
    int vp[2];
    struct iovec in[2] = {{got, 2}, {ab, 2}};
    static char wide[2][65536];
    struct iovec large[2] = {{wide[0], 4}, {wide[1], sizeof wide[1]}};
    pipe(vp);
    alarm(20);
    check("writev_pipe", writev(vp[1], two, 1) == 2 && readv(vp[0], in, 2) == 2 && !memcmp(got, "ab", 2));
    check("readv_pipe", writev(vp[1], two, 2) == 4 && readv(vp[0], in, 2) == 4 && !memcmp(got, "ab", 2) &&
                            !memcmp(ab, "cd", 2));
    memcpy(ab, "ab", 2);
    check("readv_large", writev(vp[1], two, 2) == 4 && readv(vp[0], large, 2) == 4 && !memcmp(wide[0], "abcd", 4));
    check("readv_file", lseek(vf, 1, SEEK_SET) == 1 && readv(vf, in, 2) == 4 && !memcmp(got, "bb", 2) &&
                            !memcmp(ab, "cd", 2));
    alarm(0);
    int on = 1, sp[2];
    signal(SIGIO, on_sigio);
    pipe(sp);
    check("fioasync", fcntl(sp[0], F_SETOWN, getpid()) == 0 && fcntl(sp[0], F_GETOWN) == getpid() &&
                          ioctl(sp[0], FIOASYNC, &on) == 0 && (fcntl(sp[0], F_GETFL) & O_ASYNC));
    write(sp[1], "x", 1);
    for (int i = 0; i < 500 && !sigio; i++) usleep(10000);
    check("sigio", sigio == 1);
    // Another process of the tree shows in /proc: listed, with its name, parent and command line.
    pid_t child = fork();
    if (child == 0) {
        prctl(PR_SET_NAME, "sleeper");
        for (;;) pause();
    }
    char name[64], text[256] = {0};
    int listed = 0, ppid = 0, n = 0;
    for (int i = 0; i < 500; i++) {
        snprintf(name, sizeof name, "/proc/%d/stat", child);
        int fd = open(name, O_RDONLY);
        n = read(fd, text, sizeof text - 1);
        close(fd);
        if (n > 0 && strstr(text, "(sleeper)")) break;
        usleep(10000);
    }
    sscanf(strchr(text, ')') ? strchr(text, ')') + 4 : "0", "%d", &ppid);
    char wanted[16];
    snprintf(wanted, sizeof wanted, "%d", child);
    DIR *d = opendir("/proc");
    for (struct dirent *e; d && (e = readdir(d));) listed |= !strcmp(e->d_name, wanted);
    if (d) closedir(d);
    snprintf(name, sizeof name, "/proc/%d/cmdline", child);
    int fd = open(name, O_RDONLY);
    n = read(fd, text, sizeof text);
    close(fd);
    check("proc_other", listed && ppid == getpid() && n > 0 && strstr(text, "small_syscalls"));
    kill(child, SIGKILL);
    waitpid(child, 0, 0);
    return errors;
}
