// What a program made of many cooperating processes asks of the kernel: files passed over sockets,
// sender credentials, per-thread clocks, other processes under /proc and what a peer leaves behind
// when it ends.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int errors;

static void check(const char *name, int ok) {
    printf("%s %s%s%s\n", name, ok ? "ok" : "FAILED", ok ? "" : ": ", ok ? "" : strerror(errno));
    fflush(stdout);
    errors += !ok;
    errno = 0; // the next failure tells its own error
}

// Only the lower half of the register of an int counts.
static void upper_halves(void) {
    int fd = memfd_create("upper", 0);
    ftruncate(fd, 4096);
    long junk = 0x24L << 32;
    check("write", syscall(SYS_write, fd | junk, "abc", 3) == 3);
    char *p = (char *)syscall(SYS_mmap, 0, 4096, PROT_READ, MAP_SHARED, fd | junk, 0);
    check("mmap_fd", p != MAP_FAILED && !memcmp(p, "abc", 3));
    check("close", syscall(SYS_close, fd | junk) == 0);
}

// /proc/self/fd/N opens the file again: its own mode and its own position.
static void reopen(void) {
    int fd = memfd_create("reopen", MFD_ALLOW_SEALING);
    char path[64], b[8] = {0};
    write(fd, "hello", 5);
    snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
    int ro = open(path, O_RDONLY | O_CLOEXEC);
    check("reopen", ro >= 0);
    check("reopen_mode", (fcntl(ro, F_GETFL) & O_ACCMODE) == O_RDONLY);
    check("reopen_write", write(ro, "x", 1) == -1 && errno == EBADF);
    check("reopen_position", read(ro, b, 5) == 5 && !strcmp(b, "hello"));
    pwrite(fd, "J", 1, 0);
    check("reopen_same", pread(ro, b, 1, 0) == 1 && b[0] == 'J');
    check("reopen_map", mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, ro, 0) == MAP_FAILED &&
                            errno == EACCES);
    close(ro);
    close(fd);
}

static void *stop(void *lock) {
    pthread_mutex_lock(lock);
    return 0;
}

// The links of /proc/self/task count the threads.
static void threads(void) {
    struct stat s;
    pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
    pthread_t t;
    check("one_thread", !stat("/proc/self/task", &s) && s.st_nlink == 3);
    pthread_mutex_lock(&lock);
    pthread_create(&t, 0, stop, &lock);
    check("two_threads", !stat("/proc/self/task", &s) && s.st_nlink == 4);
    pthread_mutex_unlock(&lock);
    pthread_join(t, 0);
}

static void sysctls(void) {
    static const char *const names[] = {
        "fs/inotify/max_user_watches", "fs/inotify/max_user_instances",
        "fs/inotify/max_queued_events", "fs/pipe-max-size",
        "kernel/yama/ptrace_scope", "kernel/randomize_va_space",
        "kernel/cap_last_cap",
    };
    for (unsigned i = 0; i < sizeof names / sizeof *names; i++) {
        char path[96], b[32] = {0};
        snprintf(path, sizeof path, "/proc/sys/%s", names[i]);
        int fd = open(path, O_RDONLY);
        check(names[i], fd >= 0 && read(fd, b, 31) > 1 && b[strlen(b) - 1] == '\n');
        close(fd);
    }
}

// A structure in memory the call cannot use is EFAULT, not the end of the process.
static void bad_pointers(void) {
    char *p = mmap(0, 4 * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    char *none = p + 2 * 4096;
    mprotect(p, 4096, PROT_READ);
    mprotect(none, 4096, PROT_NONE);
    munmap(p + 3 * 4096, 4096);
#define FAULTS(name, call) check(name, (errno = 0, (call) == -1) && errno == EFAULT)
    FAULTS("getrlimit_readonly", syscall(SYS_prlimit64, 0, RLIMIT_NPROC, 0, p));
    FAULTS("getrlimit_unmapped", getrlimit(RLIMIT_NPROC, (void *)(p + 3 * 4096)));
    FAULTS("stat_readonly", syscall(SYS_newfstatat, AT_FDCWD, "/", p, 0));
    FAULTS("uname_across", uname((void *)(none - 100)));
    FAULTS("open_none", open(none, O_RDONLY));
    FAULTS("clock_readonly", syscall(SYS_clock_gettime, CLOCK_MONOTONIC, p));
    FAULTS("sleep_kernel", syscall(SYS_nanosleep, 0xffff800000000000UL, 0));
    int ends[2];
    pipe(ends);
    FAULTS("write_none", write(ends[1], none, 4));
    check("write_nothing", write(ends[1], none, 0) == 0);
    write(ends[1], "data", 4);
    FAULTS("read_readonly", read(ends[0], p, 4));
    check("read_after", read(ends[0], none - 8, 4) == 4 && !memcmp(none - 8, "data", 4));
    FAULTS("socketpair_readonly", socketpair(AF_UNIX, SOCK_STREAM, 0, (int *)p));
    check("poll_nothing", poll(0, 0, 0) == 0 && syscall(SYS_poll, none, 0, 0) == 0);
}

// One read, and the credentials that came with it.
static int from(int s, char *text, int cap, int flags, struct ucred *who) {
    char ctl[256] = {0};
    struct iovec v = {text, cap};
    struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = ctl, .msg_controllen = 256};
    memset(who, 0xff, sizeof *who);
    int r = recvmsg(s, &m, flags);
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); r >= 0 && c; c = CMSG_NXTHDR(&m, c))
        if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_CREDENTIALS)
            memcpy(who, CMSG_DATA(c), sizeof *who);
    return r;
}

static int claim(int s, struct ucred who) {
    char ctl[CMSG_SPACE(sizeof who)] = {0};
    struct iovec v = {"c", 1};
    struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = ctl,
                       .msg_controllen = sizeof ctl};
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = SCM_CREDENTIALS;
    c->cmsg_len = CMSG_LEN(sizeof who);
    memcpy(CMSG_DATA(c), &who, sizeof who);
    return sendmsg(s, &m, 0);
}

// SCM_CREDENTIALS names who sent each message, not who made the pair.
static void credentials(int type, const char *kind) {
    char name[64], b[16];
    int s[2], on = 1, status;
    struct ucred who;
#define CHECK(what, ok) (snprintf(name, sizeof name, "%s_%s", kind, what), check(name, ok))
    socketpair(AF_UNIX, type, 0, s);
    setsockopt(s[0], SOL_SOCKET, SO_PASSCRED, &on, sizeof on);
    write(s[1], "aa", 2);
    pid_t child = fork();
    if (!child) {
        write(s[1], "bb", 2);
        setresuid(1000, 1000, 1000);
        write(s[1], "cc", 2);
        struct ucred lie = {getppid(), 1000, 0};
        _exit(claim(s[1], lie) == -1 && errno == EPERM ? 0 : 1);
    }
    waitpid(child, &status, 0);
    CHECK("no_lies", status == 0);
    // A read does not join the bytes of two senders.
    CHECK("peek", from(s[0], b, 16, MSG_PEEK, &who) == 2 && who.pid == getpid());
    CHECK("mine", from(s[0], b, 16, 0, &who) == 2 && b[0] == 'a' && who.pid == getpid() &&
                      who.uid == 0 && who.gid == 0);
    CHECK("child", from(s[0], b, 16, 0, &who) == 2 && b[0] == 'b' && who.pid == child &&
                       who.uid == 0);
    CHECK("child_user", from(s[0], b, 16, 0, &who) == 2 && b[0] == 'c' && who.pid == child &&
                            who.uid == 1000 && who.gid == 0);
    struct ucred other = {getpid(), 33, 44};
    CHECK("claim", claim(s[1], other) == 1 && from(s[0], b, 16, 0, &who) == 1 &&
                       who.pid == getpid() && who.uid == 33 && who.gid == 44);
    // The other end did not ask.
    write(s[0], "d", 1);
    CHECK("not_asked", from(s[1], b, 16, 0, &who) == 1 && who.pid == -1);
    close(s[0]);
    close(s[1]);
}

static double seconds(clockid_t clock) {
    struct timespec t = {0};
    return clock_gettime(clock, &t) ? -1 : t.tv_sec + t.tv_nsec / 1e9;
}

static void *spin(void *p) {
    pthread_mutex_t *locks = p;
    setpriority(PRIO_PROCESS, 0, 7);
    while (seconds(CLOCK_THREAD_CPUTIME_ID) < 0.1)
        ;
    pthread_mutex_unlock(&locks[0]);
    pthread_mutex_lock(&locks[1]);
    return 0;
}

// What each thread has of its own, and what the processor may not have.
static void by_thread(void) {
    pthread_mutex_t locks[2] = {PTHREAD_MUTEX_INITIALIZER, PTHREAD_MUTEX_INITIALIZER};
    pthread_t t;
    clockid_t its, mine;
    struct rusage all, one;
    pthread_mutex_lock(&locks[0]);
    pthread_mutex_lock(&locks[1]);
    pthread_create(&t, 0, spin, locks);
    pthread_mutex_lock(&locks[0]);
    double its_time = !pthread_getcpuclockid(t, &its) ? seconds(its) : -1;
    check("thread_clock", its_time >= 0.1);
    check("process_clock", !clock_getcpuclockid(getpid(), &mine) && seconds(mine) >= its_time);
    check("no_clock", clock_gettime((clockid_t)(~99999999u << 3 | 6), &(struct timespec){0}) == -1 && errno == EINVAL);
    getrusage(RUSAGE_SELF, &all);
    getrusage(RUSAGE_THREAD, &one);
    // Whole CPU time: how much of it is the user's is what the ticks found, maybe none.
    check("thread_usage", (all.ru_utime.tv_sec + all.ru_stime.tv_sec) * 1000000 +
                                  all.ru_utime.tv_usec + all.ru_stime.tv_usec >
                              (one.ru_utime.tv_sec + one.ru_stime.tv_sec) * 1000000 +
                                  one.ru_utime.tv_usec + one.ru_stime.tv_usec);
    check("thread_nice", getpriority(PRIO_PROCESS, 0) == 0);
    pthread_mutex_unlock(&locks[1]);
    pthread_join(t, 0);
    check("nice", setpriority(PRIO_PROCESS, 0, -1) == -1 && errno == EACCES);
    check("barrier", syscall(SYS_membarrier, 8, 0) == -1 && errno == EPERM &&
                         (syscall(SYS_membarrier, 0, 0) & 24) == 24 &&
                         !syscall(SYS_membarrier, 16, 0) && !syscall(SYS_membarrier, 8, 0));
    check("keys", syscall(SYS_pkey_alloc, 0, 0) == -1 && errno == ENOSPC &&
                      syscall(SYS_pkey_alloc, 1, 0) == -1 && errno == EINVAL);
    char b[8];
    check("random_flags", syscall(SYS_getrandom, b, 8, 8) == -1 && errno == EINVAL &&
                              syscall(SYS_getrandom, b, 8, 1) == 8);
    check("ptracer", !prctl(0x59616d61, getpid(), 0, 0, 0));
    check("slack", prctl(PR_GET_TIMERSLACK) == 50000 && !prctl(PR_SET_TIMERSLACK, 7) &&
                       prctl(PR_GET_TIMERSLACK) == 7 && !prctl(PR_SET_TIMERSLACK, 0));
}

static int give(int s, int fd) {
    char c = 'x', control[CMSG_SPACE(sizeof(int))] = {0};
    struct iovec io = {&c, 1};
    struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = control,
                       .msg_controllen = sizeof control};
    struct cmsghdr *h = CMSG_FIRSTHDR(&m);
    h->cmsg_level = SOL_SOCKET;
    h->cmsg_type = SCM_RIGHTS;
    h->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(h), &fd, sizeof fd);
    return sendmsg(s, &m, 0) == 1;
}

static int take(int s) {
    char c, control[CMSG_SPACE(sizeof(int))] = {0};
    struct iovec io = {&c, 1};
    struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = control,
                       .msg_controllen = sizeof control};
    int fd = -1;
    if (recvmsg(s, &m, 0) == 1 && CMSG_FIRSTHDR(&m))
        memcpy(&fd, CMSG_DATA(CMSG_FIRSTHDR(&m)), sizeof fd);
    return fd;
}

// A process is given a file it has: closing one of them leaves the others working.
static void given_back(void) {
    int s[2], kept[64], same = 1;
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    for (int i = 0; i < 64; i++) {
        int fd = syscall(SYS_memfd_create, "given", 0);
        write(fd, "0123456789", 10);
        give(s[0], fd);
        kept[i] = take(s[1]);
        close(fd);
    }
    for (int i = 0; i < 64; i++) {
        close(syscall(SYS_memfd_create, "other", 0));
        same &= lseek(kept[i], 0, SEEK_CUR) == 10 && lseek(kept[i], i % 10, SEEK_SET) == i % 10;
    }
    for (int i = 0; i < 64; i++)
        same &= lseek(kept[i], 0, SEEK_CUR) == i % 10 && !close(kept[i]);
    check("given_back", same);
    close(s[0]);
    close(s[1]);
}

// What /proc says of another process, and what may be written there.
static void other_process(void) {
    int in[2], out[2];
    char c, name[64], b[64] = {0};
    struct stat s;
    pipe(in);
    pipe(out);
    pid_t child = fork();
    if (!child) {
        pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
        pthread_t t;
        pthread_mutex_lock(&lock);
        pthread_create(&t, 0, stop, &lock);
        write(out[1], "r", 1);
        read(in[0], &c, 1);
        int fd = open("/proc/self/oom_score_adj", O_RDONLY);
        _exit(read(fd, b, 63) == 4 && !strcmp(b, "300\n") ? 0 : 1);
    }
    read(out[0], &c, 1);
    snprintf(name, sizeof name, "/proc/%d/task", child);
    check("other_threads", !stat(name, &s) && s.st_nlink == 4);
    snprintf(name, sizeof name, "/proc/%d/task/%d/stat", child, child);
    check("other_thread", !access(name, R_OK));
    snprintf(name, sizeof name, "/proc/%d/oom_score_adj", child);
    int fd = open(name, O_RDWR);
    check("other_oom", fd >= 0 && write(fd, "300", 3) == 3);
    close(fd);
    fd = open("/proc/self/oom_score_adj", O_RDONLY);
    check("own_oom", read(fd, b, 63) == 2 && !strcmp(b, "0\n"));
    close(fd);
    write(in[1], "g", 1);
    int status;
    waitpid(child, &status, 0);
    check("told_oom", status == 0);
    check("own_statm", !access("/proc/self/statm", R_OK));
}

/* A peer that ends, however it ends and whatever it left unread: what it sent arrives, then the end.
 * When something was left unread ECONNRESET comes once: after what waits in a stream, before it in a
 * seqpacket socket. */
static void ended_peers(int type, const char *name) {
    for (int unread = 0; unread < 2; unread++)
        for (int how = 0; how < 3; how++) {
            int s[2];
            char b[16], what[64];
            socketpair(AF_UNIX, type, 0, s);
            pid_t child = fork();
            if (!child) {
                close(s[0]);
                write(s[1], "abc", 3);
                char go;
                if (unread) recv(s[1], &go, 1, MSG_PEEK);
                if (how == 0) _exit(0);
                if (how == 1) kill(getpid(), SIGSEGV);
                pause();
            }
            close(s[1]);
            if (unread) write(s[0], "zz", 2);
            struct pollfd p = {s[0], POLLIN, 0};
            poll(&p, 1, 5000);
            if (how == 2) kill(child, SIGKILL);
            waitpid(child, 0, 0);
            int reset = 0;
            int first = read(s[0], b, sizeof b);
            if (first < 0 && errno == ECONNRESET && type == SOCK_SEQPACKET) {
                reset++;
                first = read(s[0], b, sizeof b);
            }
            int then = read(s[0], b, sizeof b);
            if (then < 0 && errno == ECONNRESET && type == SOCK_STREAM) {
                reset++;
                then = read(s[0], b, sizeof b);
            }
            snprintf(what, sizeof what, "ended_peer %s unread=%d how=%d", name, unread, how);
            check(what, first == 3 && then == 0 && reset == unread);
            close(s[0]);
        }
}

int main(void) {
    upper_halves();
    reopen();
    threads();
    sysctls();
    bad_pointers();
    by_thread();
    given_back();
    other_process();
    credentials(SOCK_STREAM, "stream");
    credentials(SOCK_SEQPACKET, "seqpacket");
    credentials(SOCK_DGRAM, "dgram");
    ended_peers(SOCK_STREAM, "stream");
    ended_peers(SOCK_SEQPACKET, "seqpacket");
    printf("end %d\n", errors);
    return errors != 0;
}
