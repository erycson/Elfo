// A program with several threads keeps a helper, forked before them, that forks its workers: each
// request goes over a seqpacket socket with a shared memory file and the socket the worker answers
// on. The program then looks at the new worker in /proc, thread by thread, and in its memory,
// while the worker before it ends. Nothing of this waits for anything but the other processes.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define ROUNDS 200
#define THREADS 3
// Below any time limit inside the loader (2 s), and above what a look takes with the processors
// shared among several times as many busy programs, where each step waits for its turn.
#define SLOW_MS 1900

struct hello {
    pid_t pid;
    pid_t tid[THREADS];
    void *secret;
};

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void fail(const char *what, int round) {
    printf("FAILED round %d: %s (errno %d)\n", round, what, errno);
    fflush(stdout);
    _exit(1);
}

static void *idle(void *tid) {
    if (tid)
        __atomic_store_n((pid_t *)tid, gettid(), __ATOMIC_SEQ_CST);
    for (;;)
        pause();
}

static int send_fds(int s, const void *data, size_t n, int a, int b) {
    int fds[2] = {a, b};
    char room[CMSG_SPACE(sizeof fds)] = {0};
    struct iovec v = {(void *)data, n};
    struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = room, .msg_controllen = sizeof room};
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = SCM_RIGHTS;
    c->cmsg_len = CMSG_LEN(sizeof fds);
    memcpy(CMSG_DATA(c), fds, sizeof fds);
    return sendmsg(s, &m, MSG_NOSIGNAL) == (ssize_t)n;
}

static ssize_t receive_fds(int s, void *data, size_t n, int fds[2]) {
    char room[CMSG_SPACE(2 * sizeof(int))];
    struct iovec v = {data, n};
    struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = room, .msg_controllen = sizeof room};
    ssize_t r = recvmsg(s, &m, 0);
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    if (r > 0 && c && c->cmsg_type == SCM_RIGHTS)
        memcpy(fds, CMSG_DATA(c), 2 * sizeof(int));
    return r;
}

static void worker(int memory, int channel, int round) {
    static pid_t tids[THREADS];
    static int secret;
    secret = 1000 + round;
    prctl(PR_SET_NAME, "worker");
    int *shared = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, memory, 0);
    if (shared == MAP_FAILED)
        _exit(2);
    struct hello h = {.pid = getpid(), .secret = &secret};
    for (int i = 0; i < THREADS; i++) {
        pthread_t t;
        pthread_create(&t, 0, idle, &tids[i]);
        while (!(h.tid[i] = __atomic_load_n(&tids[i], __ATOMIC_SEQ_CST)))
            usleep(100);
    }
    *shared = round;
    if (send(channel, &h, sizeof h, MSG_NOSIGNAL) != sizeof h)
        _exit(3);
    idle(0);
}

static void helper(int s) {
    signal(SIGCHLD, SIG_DFL);
    int round, fds[2];
    while (receive_fds(s, &round, sizeof round, fds) > 0) {
        while (waitpid(-1, 0, WNOHANG) > 0)
            ;
        if (!fork()) {
            close(s);
            worker(fds[0], fds[1], round);
        }
        close(fds[0]);
        close(fds[1]);
    }
    kill(0, SIGKILL);
}

static long slowest;

// Reads a file of /proc and says how much there was.
static ssize_t look(const char *path, char *text, size_t room) {
    long start = now_ms();
    ssize_t n = 0, r;
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd >= 0) {
        while (n < (ssize_t)room - 1 && (r = read(fd, text + n, room - 1 - n)) > 0)
            n += r;
        close(fd);
    }
    text[n] = 0;
    long took = now_ms() - start;
    if (took > slowest)
        slowest = took;
    if (took > SLOW_MS) {
        printf("%s took %ld ms\n", path, took);
        fail("a slow look at a process", -1);
    }
    return fd < 0 ? -1 : n;
}

int main(void) {
    static char text[1 << 16];
    char path[64];
    int s[2];
    setpgid(0, 0);
    if (socketpair(AF_UNIX, SOCK_SEQPACKET, 0, s))
        fail("socketpair", -1);
    if (!fork()) {
        close(s[0]);
        helper(s[1]);
    }
    close(s[1]);
    for (int i = 0; i < 6; i++) {
        pthread_t t;
        pthread_create(&t, 0, idle, 0);
    }
    pid_t before = 0;
    for (int round = 1; round <= ROUNDS; round++) {
        int c[2], memory = memfd_create("shared", MFD_CLOEXEC);
        if (memory < 0 || ftruncate(memory, 4096) || socketpair(AF_UNIX, SOCK_SEQPACKET, 0, c))
            fail("what the worker gets", round);
        int *shared = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, memory, 0);
        if (!send_fds(s[0], &round, sizeof round, memory, c[1]))
            fail("request", round);
        close(memory);
        close(c[1]);
        struct timeval limit = {20, 0};
        setsockopt(c[0], SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit);
        // The worker before this one ends meanwhile, and is looked at as it goes.
        if (before) {
            kill(before, SIGKILL);
            snprintf(path, sizeof path, "/proc/%d/status", before);
            look(path, text, sizeof text);
        }
        struct hello h;
        if (recv(c[0], &h, sizeof h, 0) != sizeof h)
            fail("no answer from the worker", round);
        if (*shared != round)
            fail("shared memory", round);
        for (int i = 0; i < THREADS; i++) {
            snprintf(path, sizeof path, "/proc/%d/task/%d/status", h.pid, h.tid[i]);
            if (look(path, text, sizeof text) <= 0 || !strstr(text, "Threads:\t4\n"))
                fail("status of a thread", round);
        }
        snprintf(path, sizeof path, "/proc/%d/maps", h.pid);
        if (look(path, text, sizeof text) <= 0)
            fail("maps of the worker", round);
        int secret = 0;
        struct iovec l = {&secret, sizeof secret}, r = {h.secret, sizeof secret};
        long start = now_ms();
        if (process_vm_readv(h.pid, &l, 1, &r, 1, 0) != sizeof secret || secret != 1000 + round)
            fail("memory of the worker", round);
        if (now_ms() - start > SLOW_MS)
            fail("a slow look at the memory of the worker", round);
        munmap(shared, 4096);
        close(c[0]);
        before = h.pid;
    }
    fprintf(stderr, "slowest look %ld ms\n", slowest);
    puts("end 0");
    fflush(stdout);
    signal(SIGTERM, SIG_IGN);
    kill(before, SIGKILL);
    _exit(0);
}
