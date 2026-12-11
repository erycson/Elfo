#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <pthread.h>
#include <time.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>

#define N 20000
static int lfd;
static void *eco(void *a) {
    int c = accept(lfd, 0, 0);
    int one = 1; setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    char b[64]; int n;
    while ((n = recv(c, b, sizeof b, 0)) > 0) send(c, b, n, 0);
    close(c); return 0;
}
static double agora(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
int main(void) {
    struct sockaddr_in a = {0}; a.sin_family = AF_INET; a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    lfd = socket(AF_INET, SOCK_STREAM, 0);
    bind(lfd, (void *)&a, sizeof a); listen(lfd, 1);
    socklen_t l = sizeof a; getsockname(lfd, (void *)&a, &l);
    pthread_t t; pthread_create(&t, 0, eco, 0);
    int c = socket(AF_INET, SOCK_STREAM, 0);
    connect(c, (void *)&a, sizeof a);
    int one = 1; setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    char b[8] = "ping";
    double t0 = agora();
    for (int i = 0; i < N; i++) { send(c, b, 4, 0); recv(c, b, 4, 0); }
    double ms = agora() - t0;
    printf("pingpong %d idas e voltas: %.0f ms, %.1f us cada\n", N, ms, ms * 1000 / N);
    close(c); pthread_join(t, 0);
    return 0;
}
