/* poll, select, epoll, relógios e sono interrompido por sinal. */
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/select.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int falhas;
#define OK(c) do { if (!(c)) { printf("FALHOU %s:%d errno=%d\n", #c, __LINE__, errno); falhas++; } } while (0)

static long long agora(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000LL + t.tv_nsec / 1000000;
}

static void nada(int s) { (void)s; }

int main(void) {
    int p[2];
    char b[8];
    OK(pipe(p) == 0);
    struct pollfd v[3] = {{p[0], POLLIN, 0}, {p[1], POLLOUT, 0}, {-1, POLLIN, 0}};
    OK(poll(v, 3, 0) == 1);
    OK(v[0].revents == 0 && v[1].revents == POLLOUT && v[2].revents == 0);
    long long t = agora();
    OK(poll(v, 1, 60) == 0);
    OK(agora() - t >= 55);

    int e = epoll_create1(EPOLL_CLOEXEC);
    struct epoll_event ev = {EPOLLIN | EPOLLET, {.u64 = 77}}, out[4];
    OK(e >= 0 && epoll_ctl(e, EPOLL_CTL_ADD, p[0], &ev) == 0);
    OK(epoll_ctl(e, EPOLL_CTL_ADD, p[0], &ev) == -1 && errno == EEXIST);
    OK(epoll_wait(e, out, 4, 10) == 0);

    OK(write(p[1], "x", 1) == 1);
    OK(poll(v, 1, 1000) == 1 && v[0].revents == POLLIN);
    OK(epoll_wait(e, out, 4, 1000) == 1 && out[0].data.u64 == 77 && (out[0].events & EPOLLIN));
    /* EPOLLET só relata a mudança; MOD rearma. */
    OK(epoll_wait(e, out, 4, 10) == 0);
    ev.events = EPOLLIN | EPOLLONESHOT;
    OK(epoll_ctl(e, EPOLL_CTL_MOD, p[0], &ev) == 0);
    OK(epoll_wait(e, out, 4, 10) == 1);
    OK(epoll_wait(e, out, 4, 10) == 0);
    OK(epoll_ctl(e, EPOLL_CTL_DEL, p[0], 0) == 0);
    OK(epoll_ctl(e, EPOLL_CTL_DEL, p[0], 0) == -1 && errno == ENOENT);

    fd_set r, w;
    FD_ZERO(&r);
    FD_ZERO(&w);
    FD_SET(p[0], &r);
    FD_SET(p[1], &w);
    struct timeval tv = {1, 0};
    OK(select(p[1] + 1, &r, &w, 0, &tv) == 2 && FD_ISSET(p[0], &r) && FD_ISSET(p[1], &w));
    OK(read(p[0], b, sizeof b) == 1);

    /* Fim da escrita. */
    close(p[1]);
    OK(poll(v, 1, 1000) == 1 && (v[0].revents & POLLHUP));
    close(p[0]);
    OK(poll(v, 1, 0) == 1 && v[0].revents == POLLNVAL);

    /* Um filho acorda o pai pelo pipe; outro, pelo SIGCHLD. */
    OK(pipe(p) == 0);
    if (fork() == 0) {
        usleep(30000);
        _exit(write(p[1], "ok", 2) != 2);
    }
    v[0] = (struct pollfd){p[0], POLLIN, 0};
    OK(poll(v, 1, 5000) == 1 && read(p[0], b, sizeof b) == 2);
    while (wait(0) > 0) {
    }
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = nada;
    OK(sigaction(SIGCHLD, &sa, 0) == 0);
    if (fork() == 0) {
        usleep(30000);
        _exit(0);
    }
    struct timespec longo = {10, 0}, resto = {0, 0};
    t = agora();
    OK(nanosleep(&longo, &resto) == -1 && errno == EINTR);
    OK(agora() - t < 5000 && resto.tv_sec >= 8);
    OK(wait(0) > 0);

    struct timespec res, c0, c1;
    OK(clock_getres(CLOCK_MONOTONIC, &res) == 0 && res.tv_sec == 0 && res.tv_nsec > 0);
    OK(clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &c0) == 0);
    for (t = agora(); agora() - t < 50;) {
    }
    OK(clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &c1) == 0);
    OK((c1.tv_sec - c0.tv_sec) * 1000000000LL + c1.tv_nsec - c0.tv_nsec > 10000000);

    if (!falhas)
        puts("esperas: tudo certo");
    else
        printf("esperas: %d falhas\n", falhas);
    return falhas != 0;
}
