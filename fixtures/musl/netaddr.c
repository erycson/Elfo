// What a container sees of its networks.
//   netaddr server <port> <n>   accepts n connections on [::] and answers each with
//                               "<peer> <local>", then echoes one datagram the same way
//   netaddr client <name> <port> [6]   connects to <name> and prints its own view and the answer
//   netaddr show                interfaces (getifaddrs), /proc/net and resolv.conf
#include <arpa/inet.h>
#include <ifaddrs.h>
#include <netdb.h>
#include <netinet/in.h>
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

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc >= 4 && !strcmp(argv[1], "server")) return server(atoi(argv[2]), atoi(argv[3]));
    if (argc >= 4 && !strcmp(argv[1], "client"))
        return client(argv[2], argv[3], argc > 4 ? AF_INET6 : AF_INET);
    if (argc >= 2 && !strcmp(argv[1], "show")) return show();
    return 2;
}
