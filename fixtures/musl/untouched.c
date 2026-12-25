// Memory that was mapped and never touched, handed to the kernel: every call fills or reads it as
// if it had been written before. Each check has a mapping of its own, and runs in a child too.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dirent.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { MB = 1 << 20, LONG = 200000 };

static size_t size = 64 * MB;
static int bad;
static const char *path; // The file to use; one in memory without it.

#define CHECK(name, ok)                                                                            \
    do {                                                                                           \
        if (!(ok)) {                                                                               \
            printf("%s\n", name);                                                                  \
            bad++;                                                                                 \
        }                                                                                          \
    } while (0)

// The middle of a fresh mapping, not aligned to a page.
static char *fresh(void) {
    char *m = mmap(0, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    return m == MAP_FAILED ? 0 : m + size / 2 + 1000;
}

static int all(const char *p, size_t n, char c) {
    for (size_t i = 0; i < n; i++)
        if (p[i] != c)
            return 0;
    return 1;
}

static char pattern[LONG], back[LONG];

static size_t fill(int fd, char *to, size_t n) {
    size_t done = 0;
    while (done < n) {
        ssize_t r = read(fd, to + done, n - done);
        if (r <= 0)
            break;
        done += r;
    }
    return done;
}

// Sends `LONG` bytes of `from` from another process.
static void feed(int fd, const char *from) {
    if (fork() == 0) {
        for (size_t done = 0; done < LONG;) {
            ssize_t r = write(fd, from + done, LONG - done);
            if (r <= 0)
                _exit(1);
            done += r;
        }
        _exit(0);
    }
}

static void tcp(int s[2]) {
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t n = sizeof a;
    bind(l, (void *)&a, n);
    listen(l, 1);
    getsockname(l, (void *)&a, &n);
    s[0] = socket(AF_INET, SOCK_STREAM, 0);
    connect(s[0], (void *)&a, n);
    s[1] = accept(l, 0, 0);
    close(l);
}

static void stream(const char *name, int from, int to) {
    char *p = fresh();
    feed(to, pattern);
    CHECK(name, fill(from, p, LONG) == LONG && all(p, LONG, 'x'));
    // And out of it: zeros.
    p = fresh();
    feed(to, p);
    memset(back, 1, LONG);
    CHECK(name, fill(from, back, LONG) == LONG && all(back, LONG, 0));
    p = fresh();
    feed(to, pattern);
    struct iovec v[3] = {{p, 5000}, {p + 9 * MB, 5000}, {p + 20 * MB, 5000}};
    CHECK(name, readv(from, v, 3) > 0 && p[0] == 'x');
    fill(from, back, LONG - 15000);
    while (wait(0) > 0)
        ;
}

static volatile int handled;
static void on_signal(int s, siginfo_t *i, void *c) {
    char big[100000];
    memset(big, s, sizeof big);
    handled += big[7] == s && i->si_signo == s && c;
}

static void *thread(void *arg) {
    char big[100000];
    memset(big, 7, sizeof big);
    int fd = open("/dev/zero", O_RDONLY);
    int n = read(fd, big, sizeof big);
    close(fd);
    return n == sizeof big && all(big, sizeof big, 0) ? arg : 0;
}

static void run(void) {
    int fd = path ? open(path, O_RDWR | O_CREAT | O_TRUNC, 0600) : memfd_create("untouched", 0);
    CHECK("write", write(fd, pattern, LONG) == LONG);
    char *p = fresh();
    CHECK("pread", pread(fd, p, LONG, 0) == LONG && all(p, LONG, 'x'));
    lseek(fd, 0, SEEK_SET);
    p = fresh();
    CHECK("read", read(fd, p, LONG) == LONG && all(p, LONG, 'x'));
    p = fresh();
    struct iovec v[3] = {{p, 5000}, {p + 9 * MB, 5000}, {p + 20 * MB, 5000}};
    CHECK("preadv", preadv(fd, v, 3, 0) == 15000 && all(p + 20 * MB, 5000, 'x'));
    CHECK("pwrite", pwrite(fd, fresh(), LONG, 0) == LONG);
    CHECK("zeros", pread(fd, back, LONG, 0) == LONG && all(back, LONG, 0));

    int s[2];
    pipe(s);
    stream("pipe", s[0], s[1]);
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    stream("socketpair", s[0], s[1]);
    tcp(s);
    stream("tcp", s[0], s[1]);

    send(s[1], "hello", 5, 0);
    p = fresh();
    struct msghdr *h = (void *)(p + 24);
    struct iovec *io = (void *)(p + 8 * MB + 24);
    io[0] = (struct iovec){p + 16 * MB, 2};
    io[1] = (struct iovec){p + 24 * MB, 100};
    h->msg_iov = io;
    h->msg_iovlen = 2;
    CHECK("recvmsg", recvmsg(s[0], h, 0) == 5 && !memcmp(p + 24 * MB, "llo", 3));
    send(s[1], "hello", 5, 0);
    p = fresh();
    CHECK("recv", recv(s[0], p, LONG, 0) == 5 && !memcmp(p, "hello", 5));
    struct sockaddr_in *name = (void *)(fresh() + 24);
    socklen_t *len = (void *)(fresh() + 24);
    *len = sizeof *name;
    CHECK("getpeername", getpeername(s[0], (void *)name, len) == 0 && name->sin_family == AF_INET);

    send(s[1], "h", 1, 0);
    struct epoll_event *e = (void *)(fresh() + 24), in = {.events = EPOLLIN, .data.u32 = 77};
    int ep = epoll_create1(0);
    epoll_ctl(ep, EPOLL_CTL_ADD, s[0], &in);
    CHECK("epoll_wait", epoll_wait(ep, e, 8, 1000) == 1 && e->data.u32 == 77);
    fd_set *set = (void *)(fresh() + 24);
    FD_SET(s[0], set);
    struct timeval *t = (void *)(fresh() + 24);
    CHECK("select", select(s[0] + 1, set, (void *)(fresh() + 24), 0, t) == 1);
    CHECK("poll", poll((void *)(fresh() + 24), 0, 0) == 0);

    struct stat *st = (void *)(fresh() + 24);
    CHECK("fstat", syscall(SYS_fstat, fd, st) == 0 && st->st_size == LONG);
    struct timespec *ts = (void *)(fresh() + 24);
    CHECK("clock_gettime", syscall(SYS_clock_gettime, CLOCK_REALTIME, ts) == 0 && ts->tv_sec > 0);
    int d = open("/proc/self", O_RDONLY | O_DIRECTORY);
    CHECK("getdents", syscall(SYS_getdents64, d, fresh() + 24, 32768) > 0);
    close(d);
    p = fresh();
    CHECK("getcwd", syscall(SYS_getcwd, p, 4096) > 0 && *p == '/');
    CHECK("getrandom", syscall(SYS_getrandom, fresh(), LONG, 0) == LONG);

    stack_t alt = {.ss_sp = fresh() + 24, .ss_size = 256 * 1024};
    struct sigaction a = {.sa_sigaction = on_signal, .sa_flags = SA_SIGINFO | SA_ONSTACK};
    sigaction(SIGUSR1, &a, 0);
    CHECK("sigaltstack", sigaltstack(&alt, 0) == 0);
    handled = 0;
    raise(SIGUSR1);
    CHECK("signal", handled == 1);
    alt.ss_flags = SS_DISABLE;
    sigaltstack(&alt, 0);

    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setstack(&attr, fresh() + 24 + 4096 - 1024, 4 * MB);
    pthread_t id;
    void *r = 0;
    CHECK("pthread_create", pthread_create(&id, &attr, thread, &attr) == 0);
    pthread_join(id, &r);
    CHECK("thread", r == &attr);
    close(fd);
}

int main(int argc, char **argv) {
    path = argc > 1 && *argv[1] ? argv[1] : 0;
    if (argc > 2)
        size = strtoul(argv[2], 0, 0) * MB;
    memset(pattern, 'x', LONG);
    char *before = fresh();
    run();
    printf("parent %d\n", bad);
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        // Mapped by the parent, touched first by the child's kernel calls.
        int fd = open("/dev/zero", O_RDONLY);
        CHECK("inherited", read(fd, before, LONG) == LONG && all(before, LONG, 0));
        close(fd);
        run();
        printf("child %d\n", bad);
        fflush(stdout);
        _exit(0);
    }
    int status;
    waitpid(pid, &status, 0);
    printf("status %d, parent's %d\n", status, all(before, LONG, 0));
    return 0;
}
