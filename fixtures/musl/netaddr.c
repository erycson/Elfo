// What a container sees of its networks.
//   netaddr server <port> <n>   accepts n connections on [::] and answers each with
//                               "<peer> <local>", then echoes one datagram the same way
//   netaddr client <name> <port> [6]   connects to <name> and prints its own view and the answer
//   netaddr host <name> <port>  to a program of the machine: a non-blocking connect, then a
//                               datagram without connect
//   netaddr show                interfaces (getifaddrs), /proc/net and resolv.conf
//   netaddr tables              its own sockets as /proc/net and sock_diag show them
//   netaddr dnstcp <name>       asks the embedded DNS server over TCP
#include <arpa/inet.h>
#include <ifaddrs.h>
#include <netdb.h>
#include <netinet/in.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <linux/netlink.h>
#include <sys/un.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static const char *text(const struct sockaddr_storage *a, char *out) {
    char ip[64] = "?";
    if (a->ss_family == AF_INET) {
        const struct sockaddr_in *s = (const void *)a;
        inet_ntop(AF_INET, &s->sin_addr, ip, sizeof ip);
    } else if (a->ss_family == AF_INET6) {
        const struct sockaddr_in6 *s = (const void *)a;
        inet_ntop(AF_INET6, &s->sin6_addr, ip, sizeof ip);
    }
    strcpy(out, ip);
    return out;
}

static void die(const char *what) {
    perror(what);
    exit(1);
}

static int bound(int type, int port) {
    int s = socket(AF_INET6, type, 0), one = 1;
    struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    if (bind(s, (void *)&a, sizeof a)) die("bind");
    return s;
}

static int server(int port, int n) {
    int l = bound(SOCK_STREAM, port), u = bound(SOCK_DGRAM, port);
    if (listen(l, 8)) die("listen");
    puts("ready");
    fflush(stdout);
    for (int i = 0; i < n; i++) {
        struct sockaddr_storage peer, local;
        socklen_t pn = sizeof peer, ln = sizeof local;
        int c = accept(l, (void *)&peer, &pn);
        if (c < 0) die("accept");
        getsockname(c, (void *)&local, &ln);
        char p[64], q[64], line[160];
        int m = snprintf(line, sizeof line, "%s %s", text(&peer, p), text(&local, q));
        write(c, line, m);
        close(c);
        printf("tcp %s\n", line);

        char b[64];
        pn = sizeof peer;
        if (recvfrom(u, b, sizeof b, 0, (void *)&peer, &pn) < 0) die("recvfrom");
        m = snprintf(line, sizeof line, "%s", text(&peer, p));
        sendto(u, line, m, 0, (void *)&peer, pn);
        printf("udp %s\n", line);
        fflush(stdout);
    }
    return 0;
}

static int client(const char *name, const char *port, int family) {
    struct addrinfo hints = {.ai_family = family, .ai_socktype = SOCK_STREAM}, *r;
    int e = getaddrinfo(name, port, &hints, &r);
    if (e) {
        printf("resolve: %s\n", gai_strerror(e));
        return 1;
    }
    char ip[64], own[64], line[160] = {0};
    struct sockaddr_storage local, peer;
    socklen_t ln = sizeof local, pn = sizeof peer;
    int s = socket(r->ai_family, SOCK_STREAM, 0);
    if (connect(s, r->ai_addr, r->ai_addrlen)) die("connect");
    getsockname(s, (void *)&local, &ln);
    getpeername(s, (void *)&peer, &pn);
    if (read(s, line, sizeof line - 1) < 0) die("read");
    printf("to %s from %s saw %s\n", text(&peer, ip), text(&local, own), line);

    int u = socket(r->ai_family, SOCK_DGRAM, 0);
    if (sendto(u, "x", 1, 0, r->ai_addr, r->ai_addrlen) < 0) die("sendto");
    memset(line, 0, sizeof line);
    struct sockaddr_storage from;
    socklen_t fn = sizeof from;
    if (recvfrom(u, line, sizeof line - 1, 0, (void *)&from, &fn) < 0) die("recvfrom");
    printf("datagram from %s saw %s\n", text(&from, ip), line);
    return 0;
}

static void file(const char *path) {
    char b[4096];
    printf("== %s\n", path);
    FILE *f = fopen(path, "r");
    if (!f) return;
    size_t n;
    while ((n = fread(b, 1, sizeof b, f)) > 0) fwrite(b, 1, n, stdout);
    fclose(f);
}

static int show(void) {
    struct ifaddrs *all, *i;
    if (getifaddrs(&all)) die("getifaddrs");
    for (i = all; i; i = i->ifa_next) {
        if (!i->ifa_addr) continue;
        int f = i->ifa_addr->sa_family;
        if (f != AF_INET && f != AF_INET6) continue;
        struct sockaddr_storage a = {0};
        memcpy(&a, i->ifa_addr, f == AF_INET ? sizeof(struct sockaddr_in) : sizeof(struct sockaddr_in6));
        char ip[64];
        printf("if %s %s\n", i->ifa_name, text(&a, ip));
    }
    file("/proc/net/route");
    file("/proc/net/if_inet6");
    file("/proc/net/ipv6_route");
    file("/etc/resolv.conf");
    return 0;
}

static int machine(const char *name, const char *port, const char *other) {
    struct addrinfo hints = {.ai_socktype = SOCK_STREAM}, *to;
    if (getaddrinfo(name, port, &hints, &to)) die("resolve");
    int s = socket(to->ai_family, SOCK_STREAM, 0);
    fcntl(s, F_SETFL, O_NONBLOCK);
    if (connect(s, to->ai_addr, to->ai_addrlen) == 0 || errno != EINPROGRESS) die("connect");
    struct pollfd p = {s, POLLOUT, 0};
    int e = 0;
    socklen_t n = sizeof e;
    if (poll(&p, 1, 5000) != 1 || getsockopt(s, SOL_SOCKET, SO_ERROR, &e, &n)) die("poll");
    if (e) {
        printf("tcp: %s\n", strerror(e));
        return 0;
    }
    struct sockaddr_storage peer;
    socklen_t len = sizeof peer;
    char out[64], buf[200];
    if (getpeername(s, (void *)&peer, &len)) die("getpeername");
    p.events = POLLIN;
    if (poll(&p, 1, 5000) != 1) die("poll");
    ssize_t got = read(s, buf, sizeof buf - 1);
    if (got < 0) die("read");
    buf[got] = 0;
    printf("tcp %s: %s", text(&peer, out), buf);
    int u = socket(to->ai_family, SOCK_DGRAM, 0);
    if (sendto(u, "ping", 4, 0, to->ai_addr, to->ai_addrlen) != 4) die("sendto");
    p.fd = u;
    if (poll(&p, 1, 5000) != 1) die("poll");
    len = sizeof peer;
    got = recvfrom(u, buf, sizeof buf - 1, 0, (void *)&peer, &len);
    if (got < 0) die("recvfrom");
    buf[got] = 0;
    printf("udp %s: %s\n", text(&peer, out), buf);
    if (sendto(u, "again", 5, 0, to->ai_addr, to->ai_addrlen) != 5) die("sendto");
    if (poll(&p, 1, 5000) != 1) die("poll");
    got = recvfrom(u, buf, sizeof buf - 1, 0, NULL, NULL);
    if (got < 0) die("recvfrom");
    buf[got] = 0;
    printf("udp again: %s\n", buf);
    /* One socket, two programs of the machine: each answers from its own port. */
    if (other) {
        struct addrinfo *second;
        if (getaddrinfo(name, other, &hints, &second)) die("resolve");
        const struct addrinfo *order[] = {second, to, second};
        for (int i = 0; i < 3; i++) {
            if (sendto(u, "next", 4, 0, order[i]->ai_addr, order[i]->ai_addrlen) != 4) die("sendto");
            if (poll(&p, 1, 5000) != 1) die("poll");
            len = sizeof peer;
            got = recvfrom(u, buf, sizeof buf - 1, 0, (void *)&peer, &len);
            if (got < 0) die("recvfrom");
            buf[got] = 0;
            int from = ntohs(((struct sockaddr_in *)&peer)->sin_port);
            int asked = ntohs(((struct sockaddr_in *)order[i]->ai_addr)->sin_port);
            printf("udp %d %s: %s\n", i, from == asked ? "from there" : "from elsewhere", buf);
        }
    }
    return 0;
}

static void diag(int family) {
    struct {
        struct nlmsghdr h;
        unsigned char family, protocol, ext, pad;
        unsigned states;
        unsigned char id[48];
    } q = {{sizeof q, 20, NLM_F_REQUEST | NLM_F_DUMP, 1, 0}, family, IPPROTO_TCP, 0, 0, ~0u, {0}};
    int s = socket(AF_NETLINK, SOCK_RAW, 4);
    if (s < 0 || send(s, &q, sizeof q, 0) != sizeof q) die("sock_diag");
    static unsigned char b[32768];
    for (;;) {
        int n = recv(s, b, sizeof b, 0);
        if (n <= 0) die("recv");
        for (struct nlmsghdr *h = (void *)b; NLMSG_OK(h, n); h = NLMSG_NEXT(h, n)) {
            if (h->nlmsg_type == NLMSG_DONE) return;
            if (h->nlmsg_type != 20) die("reply");
            unsigned char *m = NLMSG_DATA(h);
            printf("diag state %d sport %d dport %d\n", m[1], m[4] << 8 | m[5], m[6] << 8 | m[7]);
        }
    }
}

static int tables(void) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(7100)};
    int l = socket(AF_INET, SOCK_STREAM, 0), u = socket(AF_INET, SOCK_DGRAM, 0);
    if (bind(l, (void *)&a, sizeof a) || listen(l, 8)) die("listen");
    a.sin_port = htons(7101);
    if (bind(u, (void *)&a, sizeof a)) die("bind");
    struct sockaddr_un n = {.sun_family = AF_UNIX, .sun_path = "/tables.sock"};
    int x = socket(AF_UNIX, SOCK_STREAM, 0);
    if (bind(x, (void *)&n, sizeof n) || listen(x, 1)) die("unix");
    a.sin_port = htons(7100);
    inet_pton(AF_INET, "127.0.0.1", &a.sin_addr);
    int c = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(c, (void *)&a, sizeof a)) die("connect");
    int s = accept(l, 0, 0);
    char data[1000] = {0};
    if (write(c, data, sizeof data) != sizeof data || read(s, data, sizeof data) <= 0) die("data");
    file("/proc/net/tcp");
    file("/proc/net/udp");
    file("/proc/net/unix");
    file("/proc/net/dev");
    fflush(stdout);
    diag(AF_INET);
    close(l);
    close(x);
    fflush(stdout);
    puts("closed");
    fflush(stdout);
    file("/proc/net/unix");
    return 0;
}

static int dns_over_tcp(const char *name) {
    unsigned char q[300] = {0, 0, 0, 7, 1, 0, 0, 1};
    int at = 14;
    for (const char *p = name; *p;) {
        const char *dot = strchr(p, '.');
        int n = dot ? dot - p : (int)strlen(p);
        q[at++] = n;
        memcpy(q + at, p, n);
        at += n;
        p += n + (dot != 0);
    }
    q[at++] = 0;
    q[at++] = 0;
    q[at++] = 1;
    q[at++] = 0;
    q[at++] = 1;
    q[1] = at - 2;
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(53)};
    inet_pton(AF_INET, "127.0.0.11", &a.sin_addr);
    int s = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(s, (void *)&a, sizeof a)) die("connect");
    if (write(s, q, at) != at) die("write");
    unsigned char r[512];
    int got = 0;
    while (got < 2 || got < 2 + (r[0] << 8 | r[1])) {
        int n = read(s, r + got, sizeof r - got);
        if (n <= 0) die("read");
        got += n;
    }
    if (!(r[8] << 8 | r[9])) {
        puts("no answer");
        return 1;
    }
    printf("tcp dns %d.%d.%d.%d\n", r[got - 4], r[got - 3], r[got - 2], r[got - 1]);
    return 0;
}

/* An unprivileged ping: a datagram ICMP socket, the hop limit asked for in a cmsg. */
static int ping(const char *name) {
    struct addrinfo hints = {0}, *r;
    hints.ai_socktype = SOCK_DGRAM;
    if (getaddrinfo(name, NULL, &hints, &r)) die("resolve");
    int six = r->ai_family == AF_INET6, on = 1;
    int s = socket(r->ai_family, SOCK_DGRAM, six ? IPPROTO_ICMPV6 : IPPROTO_ICMP);
    if (s < 0) die("socket");
    if (six)
        setsockopt(s, IPPROTO_IPV6, IPV6_RECVHOPLIMIT, &on, sizeof on);
    else
        setsockopt(s, IPPROTO_IP, IP_RECVTTL, &on, sizeof on);
    unsigned char m[16] = {six ? 128 : 8, 0, 0, 0, 0, 0, 0, 7, 'e', 'l', 'f', 'o'};
    if (sendto(s, m, sizeof m, 0, r->ai_addr, r->ai_addrlen) != sizeof m) die("sendto");
    struct pollfd p = {s, POLLIN, 0};
    if (poll(&p, 1, 3000) != 1) {
        puts("no answer");
        return 1;
    }
    unsigned char got[64];
    char control[64], text_of[INET6_ADDRSTRLEN + 8];
    struct sockaddr_storage from;
    struct iovec iov = {got, sizeof got};
    struct msghdr h = {0};
    h.msg_name = &from;
    h.msg_namelen = sizeof from;
    h.msg_iov = &iov;
    h.msg_iovlen = 1;
    h.msg_control = control;
    h.msg_controllen = sizeof control;
    ssize_t n = recvmsg(s, &h, 0);
    if (n < 0) die("recvmsg");
    int ttl = -1;
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&h); c; c = CMSG_NXTHDR(&h, c))
        if ((c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_TTL) ||
            (c->cmsg_level == IPPROTO_IPV6 && c->cmsg_type == IPV6_HOPLIMIT))
            memcpy(&ttl, CMSG_DATA(c), sizeof ttl);
    struct sockaddr_storage me;
    socklen_t length = sizeof me;
    getsockname(s, (struct sockaddr *)&me, &length);
    /* The kernel writes the socket's identifier, its port, into the request. */
    int same = !memcmp(got + 4, &((struct sockaddr_in *)&me)->sin_port, 2);
    printf("%zd bytes from %s type %d seq %d ident %s hops %s data %.4s\n", n, text(&from, text_of),
           got[0], got[7], same ? "own" : "other", ttl > 0 ? "yes" : "no", got + 8);
    return 0;
}

static struct sockaddr_un unix_address(const char *path) {
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    snprintf(a.sun_path, sizeof a.sun_path, "%s", path);
    return a;
}

/* A log collector: prints what arrives on a unix socket, of the stream or datagram kind. */
static int collect(const char *kind, const char *path) {
    int stream = !strcmp(kind, "stream");
    struct sockaddr_un a = unix_address(path);
    int s = socket(AF_UNIX, stream ? SOCK_STREAM : SOCK_DGRAM, 0);
    unlink(path);
    if (bind(s, (void *)&a, sizeof a) || (stream && listen(s, 8))) die("bind");
    printf("listening\n");
    char buf[4096];
    for (;;) {
        int c = stream ? accept(s, NULL, NULL) : s;
        if (c < 0) die("accept");
        ssize_t n;
        while ((n = read(c, buf, sizeof buf)) > 0) {
            fwrite(buf, 1, n, stdout);
            printf("\n");
            if (!stream) continue;
        }
        if (stream) close(c);
    }
}

static int say(const char *path, const char *text) {
    struct sockaddr_un a = unix_address(path);
    int s = socket(AF_UNIX, SOCK_STREAM, 0);
    if (connect(s, (void *)&a, sizeof a)) die("connect");
    if (write(s, text, strlen(text)) < 0) die("write");
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc >= 4 && !strcmp(argv[1], "server")) return server(atoi(argv[2]), atoi(argv[3]));
    if (argc >= 4 && !strcmp(argv[1], "client"))
        return client(argv[2], argv[3], argc > 4 ? AF_INET6 : AF_INET);
    if (argc >= 2 && !strcmp(argv[1], "show")) return show();
    if (argc >= 4 && !strcmp(argv[1], "host")) return machine(argv[2], argv[3], argv[4]);
    if (argc >= 2 && !strcmp(argv[1], "tables")) return tables();
    if (argc >= 3 && !strcmp(argv[1], "dnstcp")) return dns_over_tcp(argv[2]);
    if (argc >= 3 && !strcmp(argv[1], "ping")) return ping(argv[2]);
    if (argc >= 4 && !strcmp(argv[1], "collect")) return collect(argv[2], argv[3]);
    if (argc >= 4 && !strcmp(argv[1], "say")) return say(argv[2], argv[3]);
    return 2;
}
