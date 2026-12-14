// TCP over loopback as a program sees it. Prints one line per observation; tests/network.rs holds
// the output Linux gives.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *err(long r) {
    static char text[32];
    if (r >= 0) {
        snprintf(text, sizeof text, "%ld", r);
        return text;
    }
    switch (errno) {
    case EAGAIN: return "EAGAIN";
    case EPIPE: return "EPIPE";
    case ECONNRESET: return "ECONNRESET";
    case ECONNREFUSED: return "ECONNREFUSED";
    case EISCONN: return "EISCONN";
    case EINPROGRESS: return "EINPROGRESS";
    default: snprintf(text, sizeof text, "errno %d", errno); return text;
    }
}

static void address(const char *what, struct sockaddr_storage *a, int port) {
    char text[64] = "?";
    int p = 0;
    if (a->ss_family == AF_INET) {
        struct sockaddr_in *in = (void *)a;
        inet_ntop(AF_INET, &in->sin_addr, text, sizeof text);
        p = ntohs(in->sin_port);
    } else if (a->ss_family == AF_INET6) {
        struct sockaddr_in6 *in = (void *)a;
        inet_ntop(AF_INET6, &in->sin6_addr, text, sizeof text);
        p = ntohs(in->sin6_port);
    }
    printf("%s %s %s\n", what, text, p == port ? "listen-port" : p ? "other-port" : "no-port");
}

static void names(const char *who, int s, int port) {
    struct sockaddr_storage a;
    socklen_t n = sizeof a;
    char what[64];
    getsockname(s, (void *)&a, &n);
    snprintf(what, sizeof what, "%s name", who);
    address(what, &a, port);
    n = sizeof a;
    getpeername(s, (void *)&a, &n);
    snprintf(what, sizeof what, "%s peer", who);
    address(what, &a, port);
}

static void events(const char *what, int s) {
    struct pollfd p = {s, POLLIN | POLLOUT | POLLRDHUP, 0};
    usleep(20000);
    poll(&p, 1, 1000);
    printf("%s:%s%s%s%s%s\n", what, p.revents & POLLIN ? " in" : "", p.revents & POLLOUT ? " out" : "",
           p.revents & POLLRDHUP ? " rdhup" : "", p.revents & POLLHUP ? " hup" : "",
           p.revents & POLLERR ? " err" : "");
}

static int option(int s, int level, int name) {
    int v = -1;
    socklen_t n = sizeof v;
    getsockopt(s, level, name, &v, &n);
    return v;
}

static int listener(int family, int *port, int v6only) {
    int s = socket(family, SOCK_STREAM, 0), one = 1;
    struct sockaddr_storage a = {.ss_family = family};
    socklen_t n = family == AF_INET ? sizeof(struct sockaddr_in) : sizeof(struct sockaddr_in6);
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    if (family == AF_INET6)
        setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY, &v6only, sizeof v6only);
    if (bind(s, (void *)&a, n) || listen(s, 64))
        exit(printf("cannot listen: %d\n", errno));
    getsockname(s, (void *)&a, &n);
    *port = ntohs(family == AF_INET ? ((struct sockaddr_in *)&a)->sin_port
                                    : ((struct sockaddr_in6 *)&a)->sin6_port);
    return s;
}

static int dial(int family, int port, int nonblocking) {
    int s = socket(family, SOCK_STREAM | (nonblocking ? SOCK_NONBLOCK : 0), 0), one = 1;
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    struct sockaddr_in6 b = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    b.sin6_addr = in6addr_loopback;
    setsockopt(s, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    int r = family == AF_INET ? connect(s, (void *)&a, sizeof a) : connect(s, (void *)&b, sizeof b);
    if (nonblocking) {
        printf("nonblocking connect: %s\n", err(r));
        events("after nonblocking connect", s);
        printf("so_error %d\n", option(s, SOL_SOCKET, SO_ERROR));
    } else if (r) {
        printf("connect: %s\n", err(r));
    }
    return s;
}

static int pick(int l, int port, const char *who) {
    struct sockaddr_storage a;
    socklen_t n = sizeof a;
    int s = accept(l, (void *)&a, &n);
    if (s < 0)
        exit(printf("accept: %d\n", errno));
    if (who) {
        char what[64];
        snprintf(what, sizeof what, "%s accept", who);
        address(what, &a, port);
    }
    return s;
}

static void conversation(int l, int port, int family, const char *label, int nonblocking) {
    printf("== %s\n", label);
    int c = dial(family, port, nonblocking), s = pick(l, port, "server");
    fcntl(c, F_SETFL, 0);
    names("client", c, port);
    names("server", s, port);
    int one = 1;
    printf("nodelay %d\n", !!option(c, IPPROTO_TCP, TCP_NODELAY));
    printf("set keepalive %s\n", err(setsockopt(c, SOL_SOCKET, SO_KEEPALIVE, &one, sizeof one)));
    printf("keepalive %d sndbuf %d\n", !!option(c, SOL_SOCKET, SO_KEEPALIVE),
           option(c, SOL_SOCKET, SO_SNDBUF) > 0);
    printf("set nodelay %s\n", err(setsockopt(s, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one)));
    events("idle", s);
    char b[64] = {0};
    int waiting = 0;
    send(c, "hello", 5, 0);
    events("with data", s);
    ioctl(s, FIONREAD, &waiting);
    printf("fionread %d\n", waiting);
    printf("peek %s", err(recv(s, b, 3, MSG_PEEK)));
    printf(" %.3s\n", b);
    printf("read %s", err(recv(s, b, sizeof b, 0)));
    printf(" %.5s\n", b);
    printf("dontwait %s\n", err(recv(s, b, sizeof b, MSG_DONTWAIT)));
    struct sockaddr_in again = {.sin_family = AF_INET, .sin_port = htons(port)};
    again.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    // A connect that was non-blocking answers differently the first time.
    if (family == AF_INET && !nonblocking)
        printf("connect again %s\n", err(connect(c, (void *)&again, sizeof again)));
    printf("shutdown %s\n", err(shutdown(c, SHUT_WR)));
    events("after their shutdown", s);
    printf("read %s\n", err(recv(s, b, sizeof b, 0)));
    printf("answer %s\n", err(send(s, "bye", 3, MSG_NOSIGNAL)));
    printf("client reads %s\n", err(recv(c, b, sizeof b, 0)));
    close(s);
    events("after both ended", c);
    close(c);
}

static void closing(int l, int port) {
    printf("== the other side closes\n");
    int c = dial(AF_INET, port, 0), s = pick(l, port, NULL);
    close(c);
    char b[16];
    events("after close", s);
    printf("read %s\n", err(recv(s, b, sizeof b, 0)));
    printf("send %s\n", err(send(s, "x", 1, MSG_NOSIGNAL)));
    usleep(20000);
    printf("send %s\n", err(send(s, "x", 1, MSG_NOSIGNAL)));
    close(s);
}

static void resets(void) {
    printf("== resets\n");
    int port, l = listener(AF_INET, &port, 0);
    char b[16];
    int c = dial(AF_INET, port, 0), s = pick(l, port, NULL);
    send(c, "x", 1, 0);
    usleep(20000);
    close(s);
    events("closed with data unread", c);
    printf("read %s\n", err(recv(c, b, sizeof b, 0)));
    close(c);
    c = dial(AF_INET, port, 0);
    s = pick(l, port, NULL);
    struct linger now = {1, 0};
    printf("linger %s\n", err(setsockopt(s, SOL_SOCKET, SO_LINGER, &now, sizeof now)));
    close(s);
    events("closed with no linger", c);
    printf("read %s\n", err(recv(c, b, sizeof b, 0)));
    close(c);
    c = dial(AF_INET, port, 0);
    close(l);
    events("listener gone before accepting", c);
    printf("read %s\n", err(recv(c, b, sizeof b, 0)));
    close(c);
}

static void waiting_in_epoll(int l, int port) {
    printf("== epoll\n");
    int c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    int e = epoll_create1(0);
    struct epoll_event ev = {EPOLLIN | EPOLLET, {.fd = l}}, out[4];
    epoll_ctl(e, EPOLL_CTL_ADD, l, &ev);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    connect(c, (void *)&a, sizeof a);
    printf("listener ready %d\n", epoll_wait(e, out, 4, 2000));
    int s = accept4(l, NULL, NULL, SOCK_NONBLOCK);
    ev.data.fd = s;
    epoll_ctl(e, EPOLL_CTL_ADD, s, &ev);
    printf("nothing yet %d\n", epoll_wait(e, out, 4, 30));
    send(c, "1", 1, 0);
    printf("data %d\n", epoll_wait(e, out, 4, 2000));
    printf("same edge %d\n", epoll_wait(e, out, 4, 30));
    close(c);
    close(s);
    close(e);
}

static void bulk(int l, int port) {
    printf("== 16 MB through a forked server\n");
    fflush(stdout);
    if (fork() == 0) {
        int s = pick(l, port, NULL);
        static char b[65536];
        unsigned long sum = 0, total = 0;
        ssize_t n;
        while ((n = recv(s, b, sizeof b, 0)) > 0)
            for (ssize_t i = 0; i < n; i++, total++)
                sum += (unsigned char)b[i] ^ (total & 0xff);
        unsigned long answer[2] = {total, sum};
        send(s, answer, sizeof answer, 0);
        _exit(0);
    }
    int c = dial(AF_INET, port, 0);
    static char b[100000];
    for (int i = 0; i < 160; i++) {
        for (int j = 0; j < 100000; j++)
            b[j] = (char)((i * 100000L + j) & 0xff);
        if (send(c, b, sizeof b, 0) != sizeof b)
            printf("short send\n");
    }
    shutdown(c, SHUT_WR);
    unsigned long answer[2] = {0};
    recv(c, answer, sizeof answer, MSG_WAITALL);
    printf("received %lu sum %lu\n", answer[0], answer[1]);
    close(c);
    wait(NULL);
}

// A server that stays up, for tests/network.rs to look at from outside. With "fork" the parent
// closes its listener and a child keeps it until the standard input ends.
static void serve(int forked) {
    int port, l = listener(AF_INET, &port, 0);
    char b;
    if (forked) {
        if (fork() == 0) {
            while (read(0, &b, 1) > 0)
                ;
            _exit(0);
        }
        close(l);
    }
    printf("%d\n", port);
    fflush(stdout);
    if (forked)
        wait(NULL);
    else
        pause();
}

int main(int argc, char **argv) {
    if (argc > 1) {
        serve(!strcmp(argv[1], "fork"));
        return 0;
    }
    int port, both, six;
    int l = listener(AF_INET, &port, 0);
    conversation(l, port, AF_INET, "IPv4", 0);
    conversation(l, port, AF_INET, "IPv4, non-blocking", 1);
    closing(l, port);
    waiting_in_epoll(l, port);
    bulk(l, port);
    resets();
    int d = listener(AF_INET6, &both, 0);
    conversation(d, both, AF_INET, "IPv4 client, dual-stack server", 0);
    conversation(d, both, AF_INET6, "IPv6 client, dual-stack server", 0);
    int o = listener(AF_INET6, &six, 1);
    conversation(o, six, AF_INET6, "IPv6 only server", 0);
    printf("== refused\n");
    close(dial(AF_INET, six, 0));
    close(l);
    close(dial(AF_INET, port, 0));
    return 0;
}
