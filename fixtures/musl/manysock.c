// epoll, poll and select over several sockets at once: only the ones with something answer.
#include <arpa/inet.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <sys/epoll.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <unistd.h>

#define N 8

static void report(const char *what, int ep) {
    struct epoll_event out[32];
    int n = epoll_wait(ep, out, 32, 200);
    unsigned seen[N + 1] = {0};
    for (int i = 0; i < n; i++) seen[out[i].data.u32] = out[i].events;
    printf("%s %d:", what, n);
    for (int i = 0; i <= N; i++)
        if (seen[i]) printf(" %d=%x", i, seen[i]);
    printf("\n");
}

int main(void) {
    int a[N], b[N], ep = epoll_create1(0);
    for (int i = 0; i < N; i++) {
        int p[2];
        if (socketpair(AF_UNIX, SOCK_STREAM, 0, p)) return perror("socketpair"), 1;
        a[i] = p[0];
        b[i] = p[1];
        struct epoll_event e = {EPOLLIN | (i == 5 ? EPOLLET : 0), {.u32 = i}};
        epoll_ctl(ep, EPOLL_CTL_ADD, a[i], &e);
    }
    struct sockaddr_in at = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t len = sizeof at;
    int l = socket(AF_INET, SOCK_STREAM, 0);
    if (bind(l, (void *)&at, sizeof at) || listen(l, 4) || getsockname(l, (void *)&at, &len)) return perror("listen"), 1;
    struct epoll_event e = {EPOLLIN, {.u32 = N}};
    epoll_ctl(ep, EPOLL_CTL_ADD, l, &e);

    report("idle", ep);
    write(b[1], "x", 1);
    write(b[5], "x", 1);
    write(b[6], "x", 1);
    report("written", ep);
    report("again", ep); // the edge-triggered one is not repeated
    char c;
    read(a[1], &c, 1);
    read(a[6], &c, 1);
    close(b[3]);
    report("closed", ep);
    epoll_ctl(ep, EPOLL_CTL_DEL, a[3], 0);
    int client = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(client, (void *)&at, sizeof at)) return perror("connect"), 1;
    report("connect", ep);
    close(accept(l, 0, 0));
    struct epoll_event out = {EPOLLIN | EPOLLOUT, {.u32 = 2}};
    epoll_ctl(ep, EPOLL_CTL_MOD, a[2], &out);
    report("output", ep);

    struct pollfd f[N];
    fd_set set;
    FD_ZERO(&set);
    for (int i = 0; i < N; i++) {
        f[i] = (struct pollfd){i == 3 ? -1 : a[i], POLLIN, 0};
        if (i != 3) FD_SET(a[i], &set);
    }
    write(b[7], "x", 1);
    printf("poll %d:", poll(f, N, 200));
    for (int i = 0; i < N; i++)
        if (f[i].revents) printf(" %d=%x", i, f[i].revents);
    struct timeval t = {0, 200000};
    printf("\nselect %d:", select(a[N - 1] + 1, &set, 0, 0, &t));
    for (int i = 0; i < N; i++)
        if (i != 3 && FD_ISSET(a[i], &set)) printf(" %d", i);
    printf("\n");
    return 0;
}
