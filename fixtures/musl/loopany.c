// A connect or datagram to the unspecified address (0.0.0.0, ::, ::ffff:0.0.0.0) reaches the
// loopback, as on Linux. `reserve`: PROT_NONE ranges are not charged, also under a memory limit.
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <unistd.h>

static socklen_t address(struct sockaddr_storage *a, const char *ip, int port) {
    memset(a, 0, sizeof *a);
    if (strchr(ip, ':')) {
        struct sockaddr_in6 *s = (void *)a;
        s->sin6_family = AF_INET6;
        s->sin6_port = htons(port);
        inet_pton(AF_INET6, ip, &s->sin6_addr);
        return sizeof *s;
    }
    struct sockaddr_in *s = (void *)a;
    s->sin_family = AF_INET;
    s->sin_port = htons(port);
    inet_pton(AF_INET, ip, &s->sin_addr);
    return sizeof *s;
}

static const char *text(const struct sockaddr_storage *a) {
    static char out[4][INET6_ADDRSTRLEN];
    static int n;
    char *b = out[n++ % 4];
    const void *ip = a->ss_family == AF_INET6 ? (void *)&((struct sockaddr_in6 *)a)->sin6_addr
                                              : (void *)&((struct sockaddr_in *)a)->sin_addr;
    return inet_ntop(a->ss_family, ip, b, INET6_ADDRSTRLEN);
}

static int port_of(int fd) {
    struct sockaddr_storage a;
    socklen_t n = sizeof a;
    getsockname(fd, (void *)&a, &n);
    return ntohs(a.ss_family == AF_INET6 ? ((struct sockaddr_in6 *)&a)->sin6_port
                                         : ((struct sockaddr_in *)&a)->sin_port);
}

static int bound(const char *ip, int type) {
    struct sockaddr_storage a;
    socklen_t n = address(&a, ip, 0);
    int fd = socket(a.ss_family, type, 0);
    if (bind(fd, (void *)&a, n) || (type == SOCK_STREAM && listen(fd, 8))) {
        perror(ip);
        exit(1);
    }
    return fd;
}

static void tcp(int server, const char *ip) {
    struct sockaddr_storage to, peer, mine, from;
    socklen_t n = address(&to, ip, port_of(server));
    int fd = socket(to.ss_family, SOCK_STREAM, 0);
    if (connect(fd, (void *)&to, n)) {
        printf("tcp %s: %s\n", ip, errno == ECONNREFUSED ? "refused" : strerror(errno));
        close(fd);
        return;
    }
    socklen_t p = sizeof peer, m = sizeof mine, f = sizeof from;
    int c = accept(server, (void *)&from, &f);
    getpeername(fd, (void *)&peer, &p);
    getsockname(fd, (void *)&mine, &m);
    printf("tcp %s: peer %s local %s accepted from %s\n", ip, text(&peer), text(&mine), text(&from));
    close(c);
    close(fd);
}

static void udp(int server, const char *ip) {
    struct sockaddr_storage to, from;
    socklen_t n = address(&to, ip, port_of(server)), f = sizeof from;
    int fd = socket(to.ss_family, SOCK_DGRAM, 0);
    char b[8] = {0};
    if (sendto(fd, "x", 1, 0, (void *)&to, n) != 1) {
        printf("udp %s: %s\n", ip, strerror(errno));
    } else {
        recvfrom(server, b, sizeof b, 0, (void *)&from, &f);
        printf("udp %s: got %s from %s\n", ip, b, text(&from));
    }
    close(fd);
}

// What a Go program does at start: large reservations, each below 1 GiB, more than any
// commit allowance in total, and only then some memory it uses.
static int reserve(void) {
    size_t size = 512 << 20;
    char *kept[8];
    for (int i = 0; i < 8; i++) {
        kept[i] = mmap(0, size, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (kept[i] == MAP_FAILED) {
            printf("reserve %d: %s\n", i, strerror(errno));
            return 1;
        }
    }
    char *used = mmap(0, 4 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (used == MAP_FAILED || mprotect(kept[3] + (1 << 20), 1 << 20, PROT_READ | PROT_WRITE)) {
        printf("use: %s\n", strerror(errno));
        return 1;
    }
    memset(used, 1, 4 << 20);
    memset(kept[3] + (1 << 20), 2, 1 << 20);
    printf("reserved %d\n", used[100] + kept[3][(1 << 20) + 5]);
    return 0;
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "reserve"))
        return reserve();
    int dual = bound("::", SOCK_STREAM);
    const char *all[] = {"0.0.0.0", "::", "::ffff:0.0.0.0", "127.0.0.1", "::1"};
    for (int i = 0; i < 5; i++)
        tcp(dual, all[i]);
    int only4 = bound("0.0.0.0", SOCK_STREAM);
    tcp(only4, "0.0.0.0");
    tcp(only4, "::");
    int datagrams = bound("::", SOCK_DGRAM);
    udp(datagrams, "0.0.0.0");
    udp(datagrams, "::");
    return 0;
}
