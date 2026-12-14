/* Sockets: socketpair, TCP, UDP, AF_UNIX, waiting, fork and errors. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int failures;
#define OK(c) do { if (!(c)) { printf("FAILED %s:%d errno=%d\n", #c, __LINE__, errno); failures++; } } while (0)

static char b[200000];

static void pairs(void) {
    int p[2];
    OK(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, p) == 0);
    struct stat st;
    OK(fstat(p[0], &st) == 0 && S_ISSOCK(st.st_mode));
    OK(fcntl(p[0], F_GETFD) == FD_CLOEXEC);
    OK(write(p[0], "abc", 3) == 3);
    int n = 0;
    OK(ioctl(p[1], FIONREAD, &n) == 0 && n == 3);
    OK(recv(p[1], b, 10, MSG_PEEK) == 3 && read(p[1], b, 10) == 3 && !memcmp(b, "abc", 3));
    OK(recv(p[1], b, 1, MSG_DONTWAIT) == -1 && errno == EAGAIN);
    OK(fcntl(p[1], F_SETFL, fcntl(p[1], F_GETFL) | O_NONBLOCK) == 0);
    OK((fcntl(p[1], F_GETFL) & O_NONBLOCK) && read(p[1], b, 1) == -1 && errno == EAGAIN);
    /* Whoever only shut down writing keeps receiving. */
    OK(shutdown(p[0], SHUT_WR) == 0 && read(p[1], b, 1) == 0);
    OK(write(p[1], "m", 1) == 1 && read(p[0], b, 9) == 1);
    close(p[0]);
    OK(read(p[1], b, 1) == 0);
    signal(SIGPIPE, SIG_IGN);
    OK(write(p[1], "x", 1) == -1 && errno == EPIPE);
    close(p[1]);

    OK(socketpair(AF_UNIX, SOCK_DGRAM, 0, p) == 0);
    OK(send(p[0], "one", 3, 0) == 3 && send(p[0], "four", 4, 0) == 4);
    OK(recv(p[1], b, 99, 0) == 3 && recv(p[1], b, 1, MSG_TRUNC) == 4);
    close(p[0]);
    close(p[1]);

    OK(socketpair(AF_UNIX, SOCK_SEQPACKET, 0, p) == 0);
    struct iovec v[2] = {{"ab", 2}, {"cd", 2}};
    OK(writev(p[0], v, 2) == 4 && send(p[0], "e", 1, 0) == 1);
    OK(recv(p[1], b, 99, 0) == 4 && !memcmp(b, "abcd", 4) && recv(p[1], b, 99, 0) == 1);
    close(p[0]);
    OK(recv(p[1], b, 99, 0) == 0);
    close(p[1]);
}

static void tcp(int family) {
    struct sockaddr_storage end = {0};
    struct sockaddr_in *v4 = (void *)&end;
    struct sockaddr_in6 *v6 = (void *)&end;
    socklen_t len = family == AF_INET ? sizeof *v4 : sizeof *v6;
    end.ss_family = family;
    if (family == AF_INET)
        v4->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    else
        v6->sin6_addr = in6addr_loopback;
    int s = socket(family, SOCK_STREAM, 0), one = 1;
    OK(s >= 0 && setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one) == 0);
    OK(bind(s, (void *)&end, len) == 0 && listen(s, 8) == 0);
    OK(getsockname(s, (void *)&end, &len) == 0);
    int type = 0;
    socklen_t tl = sizeof type;
    OK(getsockopt(s, SOL_SOCKET, SO_TYPE, &type, &tl) == 0 && type == SOCK_STREAM);

    pid_t pid = fork();
    if (pid == 0) {
        int c = accept4(s, 0, 0, SOCK_CLOEXEC);
        close(s);
        size_t total = 0;
        ssize_t k;
        while (total < sizeof b && (k = read(c, b + total, sizeof b - total)) > 0)
            total += k;
        _exit(total != sizeof b || write(c, "ready", 5) != 5);
    }
    close(s);
    int c = socket(family, SOCK_STREAM | SOCK_NONBLOCK, 0);
    OK(setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one) == 0);
    OK(connect(c, (void *)&end, len) == -1 && errno == EINPROGRESS);
    struct pollfd q = {c, POLLOUT, 0};
    int err = -1;
    tl = sizeof err;
    OK(poll(&q, 1, 5000) == 1 && getsockopt(c, SOL_SOCKET, SO_ERROR, &err, &tl) == 0 && err == 0);
    OK(fcntl(c, F_SETFL, 0) == 0);
    memset(b, 'z', sizeof b);
    OK(write(c, b, sizeof b) == sizeof b);
    int e = epoll_create1(0);
    struct epoll_event ev = {EPOLLIN | EPOLLRDHUP, {.fd = c}}, got;
    OK(epoll_ctl(e, EPOLL_CTL_ADD, c, &ev) == 0);
    OK(epoll_wait(e, &got, 1, 5000) == 1 && (got.events & EPOLLIN));
    OK(recv(c, b, 5, MSG_WAITALL) == 5 && !memcmp(b, "ready", 5));
    OK(epoll_wait(e, &got, 1, 5000) == 1 && (got.events & EPOLLRDHUP));
    OK(read(c, b, 1) == 0);
    int st;
    OK(waitpid(pid, &st, 0) == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0);
    close(c);
    close(e);

    c = socket(family, SOCK_STREAM, 0);
    OK(connect(c, (void *)&end, len) == -1 && errno == ECONNREFUSED);
    struct timeval deadline = {0, 50000};
    OK(setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &deadline, sizeof deadline) == 0);
    close(c);
}

/* What a TCP connection reports as each side ends, as Linux does. */
static int events(int fd) {
    struct pollfd q = {fd, POLLIN | POLLOUT | POLLRDHUP, 0};
    usleep(50000);
    return poll(&q, 1, 0) < 0 ? -1 : q.revents;
}

static void joined(int fd[2]) {
    struct sockaddr_in end = {AF_INET, 0, {htonl(INADDR_LOOPBACK)}};
    socklen_t len = sizeof end;
    int l = socket(AF_INET, SOCK_STREAM, 0);
    OK(bind(l, (void *)&end, len) == 0 && listen(l, 1) == 0);
    OK(getsockname(l, (void *)&end, &len) == 0);
    fd[0] = socket(AF_INET, SOCK_STREAM, 0);
    OK(connect(fd[0], (void *)&end, len) == 0);
    fd[1] = accept(l, 0, 0);
    close(l);
}

/* What netcat does at the end of its input: it stops writing and goes on waiting for the answer,
 * which arrives later from another process that then exits. */
static void answered_after_shutdown(int delayed) {
    int p[2];
    joined(p);
    pid_t child = fork();
    if (child == 0) {
        close(p[0]);
        if (delayed)
            usleep(100000);
        _exit(write(p[1], "pong", 4) == 4 ? 0 : 1);
    }
    close(p[1]);
    OK(shutdown(p[0], SHUT_WR) == 0);
    if (!delayed)
        usleep(100000);
    struct pollfd w = {.fd = p[0], .events = POLLIN};
    OK(poll(&w, 1, 10000) == 1 && (w.revents & POLLIN));
    OK(read(p[0], b, 8) == 4);
    OK(poll(&w, 1, 10000) == 1 && read(p[0], b, 8) == 0);
    close(p[0]);
    OK(waitpid(child, 0, 0) == child);
}

/* A connect in the background that nobody answers: the first write says why, later ones that
 * the pipe is broken. */
static void refused(void) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t n = sizeof a;
    int l = socket(AF_INET, SOCK_STREAM, 0);
    OK(bind(l, (void *)&a, n) == 0 && getsockname(l, (void *)&a, &n) == 0);
    close(l);
    int s = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    struct timespec before, after;
    clock_gettime(CLOCK_MONOTONIC, &before);
    OK(connect(s, (void *)&a, n) == -1 && errno == EINPROGRESS);
    struct pollfd w = {.fd = s, .events = POLLOUT};
    OK(poll(&w, 1, 10000) == 1 && (w.revents & (POLLOUT | POLLERR)) == (POLLOUT | POLLERR));
    // A refusal on the loopback is immediate: no SYN is sent again.
    clock_gettime(CLOCK_MONOTONIC, &after);
    OK((after.tv_sec - before.tv_sec) * 1000 + (after.tv_nsec - before.tv_nsec) / 1000000 < 1000);
    OK(send(s, "x", 1, MSG_NOSIGNAL) == -1 && errno == ECONNREFUSED);
    OK(send(s, "x", 1, MSG_NOSIGNAL) == -1 && errno == EPIPE);
    close(s);
}

static void half_close(void) {
    int in = POLLIN | POLLOUT | POLLRDHUP;
    int p[2];
    joined(p);
    OK(events(p[1]) == POLLOUT);
    OK(write(p[0], "x", 1) == 1 && shutdown(p[0], SHUT_WR) == 0);
    OK(events(p[1]) == in);
    OK(events(p[0]) == POLLOUT);
    OK(read(p[1], b, 1) == 1 && events(p[1]) == in);
    OK(shutdown(p[1], SHUT_WR) == 0);
    OK(events(p[1]) == (in | POLLHUP) && events(p[0]) == (in | POLLHUP));
    close(p[0]);
    close(p[1]);

    joined(p);
    close(p[0]);
    OK(events(p[1]) == in);
    close(p[1]);

    joined(p);
    struct linger now = {1, 0};
    OK(setsockopt(p[0], SOL_SOCKET, SO_LINGER, &now, sizeof now) == 0);
    close(p[0]);
    OK(events(p[1]) == (in | POLLHUP | POLLERR));
    close(p[1]);

    joined(p);
    OK(shutdown(p[1], SHUT_RD) == 0 && events(p[1]) == in);
    close(p[0]);
    close(p[1]);
}

static void udp(void) {
    struct sockaddr_in end = {AF_INET, 0, {htonl(INADDR_LOOPBACK)}}, from;
    socklen_t len = sizeof end, dl = sizeof from;
    int a = socket(AF_INET, SOCK_DGRAM, 0), c = socket(AF_INET, SOCK_DGRAM, 0);
    OK(bind(a, (void *)&end, len) == 0 && getsockname(a, (void *)&end, &len) == 0);
    OK(sendto(c, "ping", 4, 0, (void *)&end, len) == 4);
    OK(recvfrom(a, b, 99, 0, (void *)&from, &dl) == 4 && from.sin_addr.s_addr == end.sin_addr.s_addr);
    OK(sendto(a, "pong", 4, 0, (void *)&from, dl) == 4);
    struct iovec v = {b, 99};
    struct sockaddr_in came_from;
    struct msghdr m = {&came_from, sizeof came_from, &v, 1, 0, 0, 0};
    OK(recvmsg(c, &m, 0) == 4 && came_from.sin_port == end.sin_port);
    struct timeval deadline = {0, 50000};
    OK(setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &deadline, sizeof deadline) == 0);
    OK(recv(c, b, 9, 0) == -1 && errno == EAGAIN);
    close(a);
    close(c);
}

static void local(int type, const char *name, int is_abstract) {
    struct sockaddr_un end = {AF_UNIX, {0}}, from, mine;
    size_t k = strlen(name);
    memcpy(end.sun_path + is_abstract, name, k);
    socklen_t len = offsetof(struct sockaddr_un, sun_path) + is_abstract + k + !is_abstract;
    socklen_t dl = sizeof from;
    int s = socket(AF_UNIX, type, 0), c = socket(AF_UNIX, type, 0);
    OK(connect(c, (void *)&end, len) == -1 && errno == (is_abstract ? ECONNREFUSED : ENOENT));
    close(c);
    c = socket(AF_UNIX, type, 0);
    OK(bind(s, (void *)&end, len) == 0);
    if (!is_abstract) {
        struct stat st;
        OK(stat(name, &st) == 0 && S_ISSOCK(st.st_mode));
    }
    int other = socket(AF_UNIX, type, 0);
    OK(bind(other, (void *)&end, len) == -1 && errno == EADDRINUSE);
    close(other);
    if (type == SOCK_STREAM) {
        OK(listen(s, 1) == 0 && connect(c, (void *)&end, len) == 0);
        int x = accept(s, (void *)&from, &dl);
        OK(x >= 0 && send(c, "u", 1, 0) == 1 && recv(x, b, 9, 0) == 1);
        struct ucred u;
        socklen_t ul = sizeof u;
        OK(getsockopt(x, SOL_SOCKET, SO_PEERCRED, &u, &ul) == 0 && u.pid == getpid() && u.uid == 0);
        dl = sizeof mine;
        OK(getpeername(c, (void *)&mine, &dl) == 0 && !memcmp(mine.sun_path, end.sun_path, is_abstract + k));
        close(x);
    } else {
        struct sockaddr_un cli = {AF_UNIX, "client"};
        OK(bind(c, (void *)&cli, sizeof cli) == 0);
        OK(sendto(c, "dg", 2, 0, (void *)&end, len) == 2);
        OK(recvfrom(s, b, 99, 0, (void *)&from, &dl) == 2 && !strcmp(from.sun_path, "client"));
        OK(sendto(s, "back!", 5, 0, (void *)&from, dl) == 5 && recv(c, b, 99, 0) == 5);
        unlink("client");
    }
    close(c);
    close(s);
    if (!is_abstract) {
        /* The node remains after close; once deleted, the name becomes free again. */
        s = socket(AF_UNIX, type, 0);
        OK(bind(s, (void *)&end, len) == -1 && errno == EADDRINUSE);
        OK(unlink(name) == 0 && bind(s, (void *)&end, len) == 0 && unlink(name) == 0);
        close(s);
    }
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    const char *folder = getenv("FOLDER") ? getenv("FOLDER") : "/tmp";
    OK(chdir(folder) == 0);
    pairs();
    tcp(AF_INET);
    tcp(AF_INET6);
    half_close();
    refused();
    answered_after_shutdown(1);
    answered_after_shutdown(0);
    udp();
    local(SOCK_STREAM, "s.sock", 0);
    local(SOCK_STREAM, "elfo-abstract", 1);
    local(SOCK_DGRAM, "d.sock", 0);
    struct addrinfo *r = 0;
    OK(getaddrinfo("localhost", "80", 0, &r) == 0 && r);
    if (!failures)
        puts("network: all good");
    else
        printf("network: %d failures\n", failures);
    return failures != 0;
}
