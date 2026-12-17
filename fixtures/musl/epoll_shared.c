// An epoll set after fork and over SCM_RIGHTS is one set, as on Linux: what a process registers,
// changes or removes, and the one-shots it takes, count for all.
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(name, ok) printf("%s %s\n", name, (ok) ? "ok" : "FAILED"), fflush(stdout)

static int ep;

static int ctl(int op, int fd, unsigned events, unsigned long long data) {
    struct epoll_event e = {.events = events, .data.u64 = data};
    return epoll_ctl(ep, op, fd, &e);
}

// The data of the one event, or -1 if none came in time.
static long long next(int ms) {
    struct epoll_event e;
    return epoll_wait(ep, &e, 1, ms) == 1 ? (long long)e.data.u64 : -1;
}

static void say(int fd) { (void)!write(fd, "x", 1); }
static void hear(int fd) {
    char c;
    (void)!read(fd, &c, 1);
}

static void send_fd(int sock, int fd) {
    char c = 'f', ctrl[CMSG_SPACE(sizeof(int))] = {0};
    struct iovec io = {&c, 1};
    struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = ctrl,
                       .msg_controllen = sizeof(ctrl)};
    struct cmsghdr *h = CMSG_FIRSTHDR(&m);
    h->cmsg_level = SOL_SOCKET;
    h->cmsg_type = SCM_RIGHTS;
    h->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(h), &fd, sizeof(int));
    sendmsg(sock, &m, 0);
}

static int receive_fd(int sock) {
    char c, ctrl[CMSG_SPACE(sizeof(int))];
    struct iovec io = {&c, 1};
    struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = ctrl,
                       .msg_controllen = sizeof(ctrl)};
    int fd = -1;
    if (recvmsg(sock, &m, 0) == 1 && CMSG_FIRSTHDR(&m))
        memcpy(&fd, CMSG_DATA(CMSG_FIRSTHDR(&m)), sizeof(int));
    return fd;
}

static int done(pid_t child) {
    int st = -1;
    waitpid(child, &st, 0);
    return WIFEXITED(st) && WEXITSTATUS(st) == 0;
}

static void after_fork(void) {
    ep = epoll_create1(0);
    int up[2], down[2];
    pipe(up), pipe(down);
    pid_t child = fork();
    if (child == 0) {
        // Waits already when the parent registers.
        CHECK("child sees what the parent added", next(5000) == 1);
        CHECK("child deletes it", epoll_ctl(ep, EPOLL_CTL_DEL, up[0], 0) == -1);
        _exit(0);
    }
    usleep(100000);
    int late[2];
    pipe(late);
    say(late[1]);
    CHECK("parent adds a new pipe", ctl(EPOLL_CTL_ADD, late[0], EPOLLIN, 1) == 0);
    CHECK("child done", done(child));
    // The child never had the descriptor `up[0]` registered: its DEL above failed, as ENOENT.
    CHECK("still there", next(0) == 1);
    CHECK("add again", ctl(EPOLL_CTL_ADD, late[0], EPOLLIN, 1) == -1);
    CHECK("delete", epoll_ctl(ep, EPOLL_CTL_DEL, late[0], 0) == 0);
    CHECK("gone", next(0) == -1);
    close(ep);
}

static void from_the_child(void) {
    ep = epoll_create1(0);
    int ev = eventfd(0, 0), p[2];
    pipe(p);
    ctl(EPOLL_CTL_ADD, ev, EPOLLIN, 2);
    pid_t child = fork();
    if (child == 0) {
        _exit(epoll_ctl(ep, EPOLL_CTL_DEL, ev, 0) != 0 || ctl(EPOLL_CTL_ADD, p[0], EPOLLIN, 3) != 0);
    }
    CHECK("child changed the set", done(child));
    unsigned long long one = 1;
    write(ev, &one, 8);
    CHECK("deleted by the child", next(0) == -1);
    say(p[1]);
    CHECK("added by the child", next(1000) == 3);
    close(ep);
}

static void one_shot(void) {
    ep = epoll_create1(0);
    int p[2], go[2];
    pipe(p), pipe(go);
    ctl(EPOLL_CTL_ADD, p[0], EPOLLIN | EPOLLONESHOT, 4);
    pid_t child = fork();
    if (child == 0) {
        int got = next(5000) == 4;
        say(go[1]);
        _exit(!got);
    }
    say(p[1]);
    hear(go[0]);
    CHECK("child took the one-shot", done(child));
    CHECK("not reported twice", next(100) == -1);
    CHECK("armed again", ctl(EPOLL_CTL_MOD, p[0], EPOLLIN, 5) == 0 && next(0) == 5);
    close(ep);
}

static void sent(void) {
    int sock[2], back[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, sock);
    socketpair(AF_UNIX, SOCK_STREAM, 0, back);
    pid_t child = fork();
    if (child == 0) {
        ep = receive_fd(sock[1]);
        int ok = ep >= 0 && next(5000) == 6;
        // And the other way: what the receiver registers, the sender sees.
        int p[2];
        pipe(p);
        say(p[1]);
        ok = ok && ctl(EPOLL_CTL_ADD, p[0], EPOLLIN, 7) == 0;
        say(back[1]);
        hear(sock[1]);
        _exit(!ok);
    }
    ep = epoll_create1(0);
    send_fd(sock[0], ep);
    usleep(100000);
    int p[2];
    pipe(p);
    say(p[1]);
    ctl(EPOLL_CTL_ADD, p[0], EPOLLIN, 6);
    hear(back[0]);
    CHECK("sender removes its own", epoll_ctl(ep, EPOLL_CTL_DEL, p[0], 0) == 0);
    CHECK("sender sees the receiver's", next(1000) == 7);
    say(sock[0]);
    CHECK("receiver done", done(child));
    close(ep);
}

static void nested(void) {
    int outer = epoll_create1(0), p[2];
    ep = epoll_create1(0);
    pipe(p);
    ctl(EPOLL_CTL_ADD, p[0], EPOLLIN, 8);
    struct epoll_event e = {.events = EPOLLIN, .data.u64 = 9};
    epoll_ctl(outer, EPOLL_CTL_ADD, ep, &e);
    CHECK("outer quiet", epoll_wait(outer, &e, 1, 0) == 0);
    say(p[1]);
    CHECK("outer sees the inner", epoll_wait(outer, &e, 1, 1000) == 1 && e.data.u64 == 9);
    close(ep), close(outer);
}

// A process registers a connection of its own and closes it, or is killed: the other end sees the
// end, though others have the set.
static void own_connections(int killed) {
    ep = epoll_create1(0);
    int report[2];
    pipe(report);
    int s[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    pid_t child = fork();
    if (child == 0) {
        close(s[0]);
        int p[2];
        pipe(p);
        ctl(EPOLL_CTL_ADD, p[1], 0, 10);
        if (killed) {
            say(report[1]);
            pause();
        }
        close(p[1]);
        char c;
        _exit(read(p[0], &c, 1) != 0);
    }
    close(s[0]), close(s[1]);
    if (killed) {
        hear(report[0]);
        kill(child, SIGKILL);
        waitpid(child, 0, 0);
        CHECK("killed adder", next(100) == -1);
    } else {
        CHECK("closed by its only holder", done(child));
    }
    close(ep);
}

// Three processes, one that registers an eventfd of its own after the forks: both others watch it,
// and it lives while its owner does.
static void many(void) {
    ep = epoll_create1(0);
    int report[2], go[2];
    pipe(report), pipe(go);
    pid_t waiters[2];
    for (int i = 0; i < 2; i++) {
        waiters[i] = fork();
        if (waiters[i] == 0) {
            int ok = next(5000) == 11;
            say(report[1]);
            hear(go[0]);
            _exit(!ok);
        }
    }
    int ev = eventfd(0, 0);
    ctl(EPOLL_CTL_ADD, ev, EPOLLIN, 11);
    unsigned long long one = 1;
    write(ev, &one, 8);
    hear(report[0]), hear(report[0]);
    say(go[1]), say(go[1]);
    CHECK("first waiter", done(waiters[0]));
    CHECK("second waiter", done(waiters[1]));
    CHECK("owner still sees it", next(0) == 11);
    close(ev);
    CHECK("gone with its owner", next(0) == -1);
    close(ep);
}

int main(void) {
    after_fork();
    from_the_child();
    one_shot();
    sent();
    nested();
    own_connections(0);
    own_connections(1);
    many();
    puts("end");
    return 0;
}
