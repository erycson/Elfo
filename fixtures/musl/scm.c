// SCM_RIGHTS: descriptors of several kinds passing over AF_UNIX sockets.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static int errors;

static void check(const char *name, int ok) {
    printf("%s %s%s%s\n", name, ok ? "ok" : "FAILED", ok ? "" : ": ", ok ? "" : strerror(errno));
    fflush(stdout);
    errors += !ok;
}

static int send_msg(int s, const char *text, const int *fds, int n) {
    char ctl[CMSG_SPACE(sizeof(int) * 16)] = {0};
    struct iovec v = {(void *)text, strlen(text)};
    struct msghdr m = {0};
    m.msg_iov = &v;
    m.msg_iovlen = 1;
    if (n) {
        m.msg_control = ctl;
        m.msg_controllen = CMSG_SPACE(sizeof(int) * n);
        struct cmsghdr *c = CMSG_FIRSTHDR(&m);
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
        c->cmsg_len = CMSG_LEN(sizeof(int) * n);
        memcpy(CMSG_DATA(c), fds, sizeof(int) * n);
    }
    return sendmsg(s, &m, 0);
}

static int recv_msg(int s, char *text, int cap, int *fds, int *nfds) {
    char ctl[CMSG_SPACE(sizeof(int) * 16)] = {0};
    struct iovec v = {text, cap - 1};
    struct msghdr m = {0};
    m.msg_iov = &v;
    m.msg_iovlen = 1;
    m.msg_control = ctl;
    m.msg_controllen = sizeof(ctl);
    int r = recvmsg(s, &m, 0);
    text[r > 0 ? r : 0] = 0;
    *nfds = 0;
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    if (r >= 0 && c && c->cmsg_type == SCM_RIGHTS) {
        *nfds = (c->cmsg_len - CMSG_LEN(0)) / sizeof(int);
        memcpy(fds, CMSG_DATA(c), sizeof(int) * *nfds);
    }
    return r;
}

// The child opens things, sends them, closes everything and exits before the parent reads.
static void round_trip(int type, const char *label) {
    int s[2], fds[8], n = 0;
    char t[64], name[64];
    socketpair(AF_UNIX, type, 0, s);
    pid_t f = fork();
    if (f == 0) {
        int p[2], q[2];
        pipe(p);
        socketpair(AF_UNIX, SOCK_STREAM, 0, q);
        write(p[1], "in-pipe", 7);
        write(q[1], "in-socket", 9);
        int a = open("/tmp/scm.txt", O_CREAT | O_RDWR | O_TRUNC, 0600);
        write(a, "xx-content", 10);
        lseek(a, 3, SEEK_SET);
        int m = memfd_create("passed", 0);
        write(m, "in-memfd", 8);
        int e = eventfd(41, 0);
        int v[5] = {p[0], a, m, e, q[0]};
        _exit(send_msg(s[1], "firstmsg", v, 5) != 8 || send_msg(s[1], "2nd-msg", 0, 0) != 7);
    }
    int st = -1;
    waitpid(f, &st, 0);
    int r = recv_msg(s[0], t, sizeof(t), fds, &n);
    snprintf(name, sizeof(name), "%s_arrived", label);
    check(name, st == 0 && r == 8 && !strcmp(t, "firstmsg") && n == 5);
    if (n == 5) {
        char b[32] = {0};
        snprintf(name, sizeof(name), "%s_pipe", label);
        check(name, read(fds[0], b, sizeof(b)) == 7 && !strcmp(b, "in-pipe") && read(fds[0], b, 1) == 0);
        memset(b, 0, sizeof(b));
        snprintf(name, sizeof(name), "%s_file", label);
        check(name, read(fds[1], b, sizeof(b)) == 7 && !strcmp(b, "content"));
        memset(b, 0, sizeof(b));
        snprintf(name, sizeof(name), "%s_memfd", label);
        check(name, pread(fds[2], b, sizeof(b), 0) == 8 && !strcmp(b, "in-memfd"));
        uint64_t x = 0;
        snprintf(name, sizeof(name), "%s_eventfd", label);
        check(name, read(fds[3], &x, 8) == 8 && x == 41);
        memset(b, 0, sizeof(b));
        snprintf(name, sizeof(name), "%s_socket", label);
        check(name, read(fds[4], b, sizeof(b)) == 9 && !strcmp(b, "in-socket") && read(fds[4], b, 1) == 0);
        for (int i = 0; i < 5; i++)
            close(fds[i]);
    }
    r = recv_msg(s[0], t, sizeof(t), fds, &n);
    snprintf(name, sizeof(name), "%s_second", label);
    check(name, r == 7 && !strcmp(t, "2nd-msg") && n == 0);
    close(s[0]);
    close(s[1]);
}

// Descriptors sent in the middle of a busy stream arrive with their own bytes, not earlier or later.
static void after_plain_traffic(void) {
    enum { BEFORE = 4000, CHUNK = 100 };
    int ok = 1;
    for (int round = 0; round < 20 && ok; round++) {
        int s[2], p[2], fds[8], n = 0, st = -1;
        static char t[CHUNK * 4];
        socketpair(AF_UNIX, SOCK_STREAM, 0, s);
        pid_t f = fork();
        if (f == 0) {
            char plain[CHUNK + 1];
            memset(plain, 'a', CHUNK);
            plain[CHUNK] = 0;
            pipe(p);
            for (int i = 0; i < BEFORE / CHUNK; i++)
                send(s[1], plain, CHUNK, 0);
            int sent = send_msg(s[1], "FDS!", &p[1], 1);
            for (int i = 0; i < BEFORE / CHUNK; i++)
                send(s[1], plain, CHUNK, 0);
            _exit(sent != 4);
        }
        int total = 0, at = -1, end = -1;
        while (total < 2 * BEFORE + 4) {
            int r = recv_msg(s[0], t, sizeof(t), fds, &n);
            if (r <= 0)
                break;
            if (n == 1) {
                at = total;
                end = total + r;
                close(fds[0]);
            }
            total += r;
        }
        waitpid(f, &st, 0);
        ok = st == 0 && total == 2 * BEFORE + 4 && at >= 0 && at <= BEFORE && end > BEFORE && end <= BEFORE + 4;
        if (!ok)
            printf("round %d: total=%d at=%d end=%d\n", round, total, at, end);
        close(s[0]);
        close(s[1]);
    }
    check("after_plain_traffic", ok);
}

static int watch(int set, int op, int fd, uint32_t events, uint64_t data) {
    struct epoll_event e = {.events = events, .data.u64 = data};
    return epoll_ctl(set, op, fd, &e);
}

// The bits of the registrations (data 1, 2, 4...) that `set` reports within `ms`.
static unsigned reported(int set, int ms) {
    struct epoll_event e[8];
    unsigned all = 0;
    int n = epoll_wait(set, e, 8, ms);
    for (int i = 0; i < n; i++)
        all |= (unsigned)e[i].data.u64;
    return all;
}

// An epoll passes with what it watches: the sender closes every file and exits. The files go
// along too, as Linux forgets the registration of a file that no descriptor refers to.
static void passed_epoll(void) {
    int s[2], fds[16], n = 0, st = -1;
    char t[64] = {0};
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    pid_t f = fork();
    if (f == 0) {
        int full[2], quiet[2], pair[2], inner_pipe[2];
        pipe(full);
        pipe(quiet);
        pipe(inner_pipe);
        socketpair(AF_UNIX, SOCK_STREAM, 0, pair);
        write(full[1], "x", 1);
        write(pair[1], "y", 1);
        int event = eventfd(3, 0), set = epoll_create1(0), inner = epoll_create1(0);
        watch(inner, EPOLL_CTL_ADD, inner_pipe[0], EPOLLIN, 64);
        watch(set, EPOLL_CTL_ADD, full[0], EPOLLIN, 1);
        watch(set, EPOLL_CTL_ADD, event, EPOLLIN | EPOLLET, 2);
        watch(set, EPOLL_CTL_ADD, pair[0], EPOLLIN, 4);
        watch(set, EPOLL_CTL_ADD, quiet[0], EPOLLIN, 8);
        watch(set, EPOLL_CTL_ADD, inner, EPOLLIN, 16);
        int v[9] = {set, full[0], quiet[1], quiet[0], pair[0], event, inner, inner_pipe[0],
                    inner_pipe[1]};
        snprintf(t, sizeof(t), "%d", full[0]);
        _exit(send_msg(s[1], t, v, 9) < 0);
    }
    waitpid(f, &st, 0);
    int r = recv_msg(s[0], t, sizeof(t), fds, &n);
    check("epoll_arrived", st == 0 && r > 0 && n == 9);
    if (n != 9)
        return;
    // Out of the way of the numbers the sender used.
    for (int i = 0; i < 9; i++) {
        int high = fcntl(fds[i], F_DUPFD, 100);
        close(fds[i]);
        fds[i] = high;
    }
    int set = fds[0];
    check("epoll_events", reported(set, 2000) == 7);
    check("epoll_edge", reported(set, 0) == 5);
    // A write after the epoll arrived wakes a wait on it.
    pid_t late = fork();
    if (late == 0) {
        usleep(100000);
        _exit(write(fds[2], "z", 1) != 1);
    }
    char b[8];
    read(fds[1], b, 1);
    unsigned got = 0;
    for (int i = 0; i < 100 && !(got & 8); i++, usleep(10000))
        got = reported(set, -1);
    check("epoll_wakes", (got & 8) != 0);
    waitpid(late, &st, 0);
    // With the file back on the number it had, the registration is changed as usual.
    int number = atoi(t);
    int moved = fds[1] == number ? number : dup2(fds[1], number);
    write(fds[2], "w", 1);
    check("epoll_del", moved == number && watch(set, EPOLL_CTL_DEL, number, 0, 0) == 0);
    check("epoll_left", reported(set, 0) == (4 | 8));
    for (int i = 0; i < 9; i++)
        close(fds[i]);
    close(s[0]);
    close(s[1]);
}

int main(void) {
    after_plain_traffic();
    passed_epoll();
    round_trip(SOCK_STREAM, "stream");
    round_trip(SOCK_DGRAM, "dgram");
    round_trip(SOCK_SEQPACKET, "seqpacket");

    // Named socket: the server passes a listening socket (socket activation).
    struct sockaddr_un a = {AF_UNIX, "/tmp/scm.sock"};
    int listener = socket(AF_UNIX, SOCK_STREAM, 0);
    unlink(a.sun_path);
    bind(listener, (void *)&a, sizeof(a));
    listen(listener, 4);
    pid_t f = fork();
    if (f == 0) {
        int c = socket(AF_UNIX, SOCK_STREAM, 0), fds[2], n;
        char t[32];
        if (connect(c, (void *)&a, sizeof(a)) || recv_msg(c, t, sizeof(t), fds, &n) < 0 || n != 1)
            _exit(1);
        // Writes to the output the parent sent.
        _exit(write(fds[0], "by-owner", 8) != 8);
    }
    int c = accept(listener, 0, 0), p[2], st = -1;
    pipe(p);
    int sent = send_msg(c, "take", &p[1], 1);
    close(p[1]);
    char b[32] = {0};
    check("named", sent == 4 && read(p[0], b, sizeof(b)) == 8 && !strcmp(b, "by-owner") && read(p[0], b, 1) == 0);
    waitpid(f, &st, 0);
    check("named_child", st == 0);

    // Whoever reads with read() loses the descriptors, and they are closed.
    int s[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    pipe(p);
    send_msg(s[1], "x", &p[1], 1);
    close(p[1]);
    char ch;
    check("read_discards", read(s[0], &ch, 1) == 1 && ch == 'x' && read(p[0], b, 1) == 0);
    // Socket closed without reading: what was in it is closed too.
    pipe(p);
    send_msg(s[1], "y", &p[1], 1);
    close(p[1]);
    close(s[0]);
    struct pollfd pf = {p[0], POLLIN, 0};
    check("close_without_read", poll(&pf, 1, 2000) == 1 && read(p[0], b, 1) == 0);
    return errors;
}
