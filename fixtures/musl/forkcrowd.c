// Forks of many processes at once.
//   speed PROCESSES LOOPS: each process forks a child that ends at once and waits for it;
//     prints how many forks were made in a second, by all.
//   pass FORKERS SENDERS MESSAGES: descriptors are sent all the while to a socket that every
//     process has, and each child of the forkers takes one: it must be the one that was sent.
#define _GNU_SOURCE
#include <errno.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

struct shared {
    atomic_int next, sent, taken, wrong, failed;
    atomic_int seen[1 << 16];
};
static struct shared *s;

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void wrong(const char *what, int token) {
    atomic_fetch_add(&s->wrong, 1);
    fprintf(stderr, "message %d: %s: %s\n", token, what, strerror(errno));
}

static int transfer(int sock, int *token, int *fd, int send) {
    char room[CMSG_SPACE(sizeof(int))] = {0};
    struct iovec v = {token, sizeof *token};
    struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = room, .msg_controllen = sizeof room};
    if (send) {
        struct cmsghdr *c = CMSG_FIRSTHDR(&m);
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
        c->cmsg_len = CMSG_LEN(sizeof(int));
        memcpy(CMSG_DATA(c), fd, sizeof(int));
        return sendmsg(sock, &m, 0);
    }
    int n = recvmsg(sock, &m, 0);
    struct cmsghdr *c = n > 0 ? CMSG_FIRSTHDR(&m) : 0;
    *fd = -1;
    if (c && c->cmsg_type == SCM_RIGHTS)
        memcpy(fd, CMSG_DATA(c), sizeof(int));
    return n;
}

// Even tokens go in a pipe and odd ones in a file in memory.
static void send_all(int sock, int messages) {
    for (int token; (token = atomic_fetch_add(&s->next, 1)) < messages;) {
        int ends[2] = {-1, -1};
        if (token % 2 ? (ends[0] = memfd_create("token", 0)) < 0 : pipe(ends) != 0)
            wrong("cannot make it", token);
        else if (write(token % 2 ? ends[0] : ends[1], &token, sizeof token) != sizeof token)
            wrong("cannot write it", token);
        if (transfer(sock, &token, &ends[0], 1) != sizeof token)
            wrong("cannot send it", token);
        close(ends[0]);
        if (ends[1] >= 0)
            close(ends[1]);
        atomic_fetch_add(&s->sent, 1);
    }
}

static void take_one(int sock) {
    int token = -1, fd = -1, inside = -1;
    if (transfer(sock, &token, &fd, 0) <= 0)
        return;
    int n = token % 2 ? pread(fd, &inside, sizeof inside, 0) : read(fd, &inside, sizeof inside);
    if (n != sizeof inside || inside != token)
        wrong("not what was sent", token);
    if (atomic_fetch_add(&s->seen[token], 1) != 0)
        wrong("taken twice", token);
    atomic_fetch_add(&s->taken, 1);
}

static void fork_all(int loops, void (*child)(int), int arg, int until) {
    double last = now();
    int before = -1;
    for (int i = 0; until ? atomic_load(&s->taken) < until : i < loops; i++) {
        int taken = atomic_load(&s->taken);
        if (taken != before)
            last = now();
        before = taken;
        if (until && now() - last > 10) {
            atomic_fetch_add(&s->failed, 1);
            fprintf(stderr, "nothing came for 10 seconds, after %d of %d\n", taken, atomic_load(&s->sent));
            return;
        }
        pid_t p = fork();
        if (p == 0) {
            child(arg);
            _exit(0);
        }
        int st = 1;
        if (p < 0 || waitpid(p, &st, 0) != p || st != 0) {
            atomic_fetch_add(&s->failed, 1);
            fprintf(stderr, "fork %d: status %x: %s\n", i, st, strerror(errno));
            return;
        }
    }
}

static void nothing(int arg) {
    (void)arg;
}

int main(int argc, char **argv) {
    s = mmap(0, sizeof *s, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (argc < 4 || s == MAP_FAILED)
        return 2;
    int first = atoi(argv[2]), second = atoi(argv[3]);
    if (strcmp(argv[1], "speed") == 0) {
        double begin = now();
        for (int i = 0; i < first; i++)
            if (fork() == 0) {
                fork_all(second, nothing, 0, 0);
                _exit(0);
            }
        while (wait(0) > 0)
            ;
        printf("%.0f\n", first * second / (now() - begin));
        return atomic_load(&s->failed) != 0;
    }
    int messages = argc > 4 ? atoi(argv[4]) : 0, ends[2];
    struct timeval soon = {0, 20000};
    if (messages > 1 << 16 || socketpair(AF_UNIX, SOCK_DGRAM, 0, ends) != 0)
        return 2;
    // A child that finds nothing goes, and another is made.
    setsockopt(ends[1], SOL_SOCKET, SO_RCVTIMEO, &soon, sizeof soon);
    for (int i = 0; i < first + second; i++)
        if (fork() == 0) {
            if (i < first)
                fork_all(0, take_one, ends[1], messages);
            else
                send_all(ends[0], messages);
            _exit(0);
        }
    while (wait(0) > 0)
        ;
    printf("sent %d taken %d wrong %d failed %d\n", atomic_load(&s->sent), atomic_load(&s->taken),
           atomic_load(&s->wrong), atomic_load(&s->failed));
    return atomic_load(&s->wrong) || atomic_load(&s->failed) || atomic_load(&s->taken) != messages;
}
