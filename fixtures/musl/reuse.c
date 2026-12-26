// What `bind` and `listen` refuse on a port already held, as Linux does.
//   reuse rules                                  every rule, inside one process tree
//   reuse try  <tcp|udp> <address> <port> <opts> binds (and listens), then says what happened
//   reuse hold <tcp|udp> <address> <port> <opts> <seconds> <word>   and answers with <word>
//   reuse late <tcp> <address> <port> <opts> <seconds> <word>       the second of two bound does
// <opts>: "-", or any of "a" (SO_REUSEADDR), "p" (SO_REUSEPORT), "u" (as user 1000).
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int failures;

static socklen_t address(const char *text, int port, struct sockaddr_storage *out) {
    memset(out, 0, sizeof *out);
    if (strchr(text, ':')) {
        struct sockaddr_in6 *a = (void *)out;
        a->sin6_family = AF_INET6;
        a->sin6_port = htons(port);
        inet_pton(AF_INET6, text, &a->sin6_addr);
        return sizeof *a;
    }
    struct sockaddr_in *a = (void *)out;
    a->sin_family = AF_INET;
    a->sin_port = htons(port);
    inet_pton(AF_INET, text, &a->sin_addr);
    return sizeof *a;
}

// A socket bound to the address; -errno if `bind` refuses.
static int bound(int type, const char *text, int port, const char *opts) {
    struct sockaddr_storage a;
    socklen_t n = address(text, port, &a);
    int s = socket(a.ss_family, type, 0), one = 1;
    if (strchr(opts, 'a'))
        setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    if (strchr(opts, 'p'))
        setsockopt(s, SOL_SOCKET, SO_REUSEPORT, &one, sizeof one);
    if (strchr(opts, '6'))
        setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY, &one, sizeof one);
    if (strchr(opts, 'u'))
        seteuid(1000);
    int r = bind(s, (void *)&a, n);
    int e = errno;
    if (strchr(opts, 'u'))
        seteuid(0);
    if (r) {
        close(s);
        return -e;
    }
    return s;
}

// The same, listening if it is TCP.
static int served(int type, const char *text, int port, const char *opts) {
    int s = bound(type, text, port, opts);
    if (s < 0 || type != SOCK_STREAM)
        return s;
    if (listen(s, 16)) {
        int e = errno;
        close(s);
        return -e;
    }
    return s;
}

static void expect(const char *what, int got, int wanted) {
    int ok = wanted ? got == -wanted : got >= 0;
    if (!ok) {
        printf("FAIL %s: %s\n", what, got < 0 ? strerror(-got) : "succeeded");
        failures++;
    }
}

static int client(const char *text, int port) {
    struct sockaddr_storage a;
    socklen_t n = address(text, port, &a);
    int s = socket(a.ss_family, SOCK_STREAM, 0);
    if (connect(s, (void *)&a, n)) {
        close(s);
        return -errno;
    }
    return s;
}

// The connection one of the listeners has for us, within two seconds.
static int taken(const int *listeners, int n) {
    struct pollfd p[4];
    for (int i = 0; i < n; i++)
        p[i] = (struct pollfd){listeners[i], POLLIN, 0};
    if (poll(p, n, 2000) <= 0)
        return -ETIMEDOUT;
    for (int i = 0; i < n; i++)
        if (p[i].revents & POLLIN)
            return accept(listeners[i], 0, 0);
    return -ECONNREFUSED;
}

static void reaches(const char *what, const int *listeners, int n, int port) {
    int c = client("127.0.0.1", port);
    int a = c < 0 ? c : taken(listeners, n);
    expect(what, a, 0);
    if (a >= 0)
        close(a);
    if (c >= 0)
        close(c);
}

// The port of the socket's own name, or of its peer's.
static int port_of(int s, int peer) {
    struct sockaddr_in a = {0};
    socklen_t n = sizeof a;
    if (peer ? getpeername(s, (void *)&a, &n) : getsockname(s, (void *)&a, &n))
        return -errno;
    return ntohs(a.sin_port);
}

static void rules(void) {
    const char *any = "0.0.0.0", *lo = "127.0.0.1";
    int s, t, u;

    // Overlapping addresses, no option.
    s = served(SOCK_STREAM, any, 7001, "-");
    expect("first on 0.0.0.0", s, 0);
    expect("loopback over 0.0.0.0", bound(SOCK_STREAM, lo, 7001, "-"), EADDRINUSE);
    expect("0.0.0.0 over 0.0.0.0", bound(SOCK_STREAM, any, 7001, "-"), EADDRINUSE);
    expect("reuseaddr over a listener", bound(SOCK_STREAM, lo, 7001, "a"), EADDRINUSE);
    expect("reuseport on one side only", bound(SOCK_STREAM, any, 7001, "p"), EADDRINUSE);
    close(s);
    s = served(SOCK_STREAM, lo, 7002, "-");
    expect("first on the loopback", s, 0);
    expect("0.0.0.0 over the loopback", bound(SOCK_STREAM, any, 7002, "-"), EADDRINUSE);
    expect("another loopback address", t = served(SOCK_STREAM, "127.0.0.2", 7002, "-"), 0);
    close(s);
    close(t);
    expect("closed ports are free", s = served(SOCK_STREAM, any, 7002, "-"), 0);
    close(s);

    // SO_REUSEPORT on both.
    int l[2];
    expect("first with reuseport", l[0] = served(SOCK_STREAM, any, 7003, "p"), 0);
    expect("second with reuseport", l[1] = served(SOCK_STREAM, any, 7003, "p"), 0);
    expect("another user", bound(SOCK_STREAM, any, 7003, "pu"), EADDRINUSE);
    expect("without reuseport", bound(SOCK_STREAM, lo, 7003, "-"), EADDRINUSE);
    for (int i = 0; i < 4; i++)
        reaches("a connection to two listeners", l, 2, 7003);
    close(l[0]);
    for (int i = 0; i < 4; i++)
        reaches("a connection to the listener left", l + 1, 1, 7003);
    close(l[1]);

    // A forked worker with its own socket.
    int up[2], down[2];
    pipe(up);
    pipe(down);
    expect("the parent's listener", s = served(SOCK_STREAM, any, 7004, "p"), 0);
    pid_t child = fork();
    if (child == 0) {
        close(s);
        int w = served(SOCK_STREAM, any, 7004, "p");
        char c = w >= 0 ? 'y' : 'n';
        write(up[1], &c, 1);
        read(down[0], &c, 1);
        int a = w >= 0 ? taken(&w, 1) : w;
        _exit(a >= 0 ? 0 : 1);
    }
    char c = 'n';
    read(up[0], &c, 1);
    expect("the worker's listener", c == 'y' ? 0 : -EADDRINUSE, 0);
    close(s);
    write(down[1], &c, 1);
    t = client(lo, 7004);
    int status = 1;
    waitpid(child, &status, 0);
    expect("the worker serves", WIFEXITED(status) && !WEXITSTATUS(status) ? 0 : -ECONNREFUSED, 0);
    close(t);

    // SO_REUSEADDR: two bound sockets, one listener.
    expect("first bound, reuseaddr", s = bound(SOCK_STREAM, any, 7005, "a"), 0);
    expect("second bound, reuseaddr", t = bound(SOCK_STREAM, any, 7005, "a"), 0);
    expect("first listens", listen(s, 4) ? -errno : 0, 0);
    expect("second listens", listen(t, 4) ? -errno : 0, EADDRINUSE);
    expect("third over the listener", bound(SOCK_STREAM, any, 7005, "a"), EADDRINUSE);
    close(s);
    close(t);

    // Of two bound, the connections are for the one that listens, whichever it is.
    expect("first of two", s = bound(SOCK_STREAM, any, 7011, "a"), 0);
    expect("second of two", t = bound(SOCK_STREAM, any, 7011, "a"), 0);
    expect("the second listens", listen(t, 4) ? -errno : 0, 0);
    reaches("the second's connections", &t, 1, 7011);
    expect("name of the first", port_of(s, 0) == 7011 ? 0 : -EINVAL, 0);
    expect("name of the second", port_of(t, 0) == 7011 ? 0 : -EINVAL, 0);
    close(s);
    close(t);
    expect("first again", s = bound(SOCK_STREAM, any, 7012, "a"), 0);
    expect("second again", t = bound(SOCK_STREAM, any, 7012, "a"), 0);
    expect("the first listens", listen(s, 4) ? -errno : 0, 0);
    reaches("the first's connections", &s, 1, 7012);
    close(s);
    close(t);

    // Two clients from one port: each server sees it.
    int servers[2], from[2];
    for (int i = 0; i < 2; i++) {
        expect("a server", servers[i] = served(SOCK_STREAM, any, 7013 + i, "-"), 0);
        expect("a client's bind", from[i] = bound(SOCK_STREAM, any, 7015, "a"), 0);
    }
    for (int i = 0; i < 2; i++) {
        struct sockaddr_storage a;
        socklen_t n = address(lo, 7013 + i, &a);
        expect("connect from the port", connect(from[i], (void *)&a, n) ? -errno : 0, 0);
        expect("accepted from it", u = taken(&servers[i], 1), 0);
        expect("the peer's port", port_of(u, 1) == 7015 ? 0 : -EINVAL, 0);
        expect("the client's own", port_of(from[i], 0) == 7015 ? 0 : -EINVAL, 0);
        close(u);
    }
    for (int i = 0; i < 2; i++) {
        close(from[i]);
        close(servers[i]);
    }

    // SO_REUSEADDR over a connection in TIME_WAIT.
    expect("server", s = served(SOCK_STREAM, any, 7006, "a"), 0);
    t = client(lo, 7006);
    u = taken(&s, 1);
    expect("accepted", u, 0);
    close(u);
    close(t);
    close(s);
    expect("over TIME_WAIT without reuseaddr", bound(SOCK_STREAM, any, 7006, "-"), EADDRINUSE);
    expect("loopback over TIME_WAIT", bound(SOCK_STREAM, lo, 7006, "-"), EADDRINUSE);
    expect("over TIME_WAIT", s = served(SOCK_STREAM, any, 7006, "a"), 0);
    close(s);

    // The connection had no SO_REUSEADDR: the new socket's is not enough.
    expect("plain server", s = served(SOCK_STREAM, any, 7016, "-"), 0);
    t = client(lo, 7016);
    u = taken(&s, 1);
    close(u);
    close(t);
    close(s);
    expect("over a plain TIME_WAIT", bound(SOCK_STREAM, any, 7016, "a"), EADDRINUSE);

    // The end that closes after the other one did leaves nothing.
    expect("server of a client that leaves", s = served(SOCK_STREAM, any, 7017, "-"), 0);
    t = client(lo, 7017);
    u = taken(&s, 1);
    close(t);
    char gone;
    read(u, &gone, 1);
    close(u);
    close(s);
    expect("closed second", s = served(SOCK_STREAM, any, 7017, "-"), 0);
    close(s);

    // UDP.
    expect("udp", s = bound(SOCK_DGRAM, any, 7007, "-"), 0);
    expect("udp twice", bound(SOCK_DGRAM, any, 7007, "-"), EADDRINUSE);
    expect("udp loopback over any", bound(SOCK_DGRAM, lo, 7007, "-"), EADDRINUSE);
    expect("udp reuseaddr on one side", bound(SOCK_DGRAM, any, 7007, "a"), EADDRINUSE);
    expect("tcp of the same number", t = served(SOCK_STREAM, any, 7007, "-"), 0);
    close(s);
    close(t);
    expect("udp a", s = bound(SOCK_DGRAM, any, 7008, "a"), 0);
    expect("udp a twice", t = bound(SOCK_DGRAM, any, 7008, "a"), 0);
    close(s);
    close(t);
    expect("udp p", s = bound(SOCK_DGRAM, any, 7009, "p"), 0);
    expect("udp p twice", t = bound(SOCK_DGRAM, any, 7009, "p"), 0);
    expect("udp p, another user", bound(SOCK_DGRAM, any, 7009, "pu"), EADDRINUSE);
    close(s);
    close(t);

    // IPv6: [::] covers IPv4 unless it is V6ONLY.
    expect("v4", s = served(SOCK_STREAM, any, 7010, "-"), 0);
    expect("[::] over 0.0.0.0", bound(SOCK_STREAM, "::", 7010, "-"), EADDRINUSE);
    expect("v6 only beside 0.0.0.0", t = served(SOCK_STREAM, "::", 7010, "6"), 0);
    close(s);
    close(t);
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    if (argc > 1 && !strcmp(argv[1], "rules")) {
        rules();
        printf(failures ? "%d failures\n" : "rules ok\n", failures);
        return failures != 0;
    }
    if (argc < 6)
        return 2;
    int type = strcmp(argv[2], "udp") ? SOCK_STREAM : SOCK_DGRAM;
    // A first socket that stays bound and never listens.
    if (!strcmp(argv[1], "late"))
        bound(type, argv[3], atoi(argv[4]), argv[5]);
    int s = served(type, argv[3], atoi(argv[4]), argv[5]);
    printf("%s\n", s >= 0 ? "ok" : s == -EADDRINUSE ? "EADDRINUSE" : strerror(-s));
    if (!strcmp(argv[1], "try") || s < 0 || argc < 8)
        return s < 0;
    time_t end = time(0) + atoi(argv[6]);
    while (time(0) < end) {
        struct pollfd p = {s, POLLIN, 0};
        if (poll(&p, 1, 500) <= 0)
            continue;
        if (type == SOCK_STREAM) {
            int a = accept(s, 0, 0);
            if (a >= 0) {
                write(a, argv[7], strlen(argv[7]));
                write(a, "\n", 1);
                close(a);
            }
        } else {
            char b[64];
            struct sockaddr_storage from;
            socklen_t n = sizeof from;
            if (recvfrom(s, b, sizeof b, 0, (void *)&from, &n) >= 0)
                sendto(s, argv[7], strlen(argv[7]), 0, (void *)&from, n);
        }
    }
    return 0;
}
