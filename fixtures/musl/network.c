/* Sockets: socketpair, TCP, UDP, AF_UNIX, espera, fork e erros. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static int falhas;
#define OK(c) do { if (!(c)) { printf("FALHOU %s:%d errno=%d\n", #c, __LINE__, errno); falhas++; } } while (0)

static char b[200000];

static void pares(void) {
    int p[2];
    OK(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, p) == 0);
    struct stat st;
    OK(fstat(p[0], &st) == 0 && S_ISSOCK(st.st_mode));
    OK(fcntl(p[0], F_GETFD) == FD_CLOEXEC);
    OK(write(p[0], "abc", 3) == 3);
    int n = 0;
    OK(ioctl(p[1], FIONREAD, &n) == 0 && n == 3);
    OK(recv(p[1], b, 10, MSG_PEEK) == 3 && read(p[1], b, 10) == 3 && !memcmp(b, "abc", 3));
    OK(recv(p[1], b, 1, MSG_DONTWAIT) == -1 && errno == EAGAIN);
    OK(fcntl(p[1], F_SETFL, fcntl(p[1], F_GETFL) | O_NONBLOCK) == 0);
    OK((fcntl(p[1], F_GETFL) & O_NONBLOCK) && read(p[1], b, 1) == -1 && errno == EAGAIN);
    /* Quem só encerrou a escrita continua recebendo. */
    OK(shutdown(p[0], SHUT_WR) == 0 && read(p[1], b, 1) == 0);
    OK(write(p[1], "m", 1) == 1 && read(p[0], b, 9) == 1);
    close(p[0]);
    OK(read(p[1], b, 1) == 0);
    signal(SIGPIPE, SIG_IGN);
    OK(write(p[1], "x", 1) == -1 && errno == EPIPE);
    close(p[1]);

    OK(socketpair(AF_UNIX, SOCK_DGRAM, 0, p) == 0);
    OK(send(p[0], "um", 2, 0) == 2 && send(p[0], "dois", 4, 0) == 4);
    OK(recv(p[1], b, 99, 0) == 2 && recv(p[1], b, 1, MSG_TRUNC) == 4);
    close(p[0]);
    close(p[1]);

    OK(socketpair(AF_UNIX, SOCK_SEQPACKET, 0, p) == 0);
    struct iovec v[2] = {{"ab", 2}, {"cd", 2}};
    OK(writev(p[0], v, 2) == 4 && send(p[0], "e", 1, 0) == 1);
    OK(recv(p[1], b, 99, 0) == 4 && !memcmp(b, "abcd", 4) && recv(p[1], b, 99, 0) == 1);
    close(p[0]);
    OK(recv(p[1], b, 99, 0) == 0);
    close(p[1]);
}

static void tcp(int familia) {
    struct sockaddr_storage end = {0};
    struct sockaddr_in *v4 = (void *)&end;
    struct sockaddr_in6 *v6 = (void *)&end;
    socklen_t len = familia == AF_INET ? sizeof *v4 : sizeof *v6;
    end.ss_family = familia;
    if (familia == AF_INET)
        v4->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    else
        v6->sin6_addr = in6addr_loopback;
    int s = socket(familia, SOCK_STREAM, 0), um = 1;
    OK(s >= 0 && setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &um, sizeof um) == 0);
    OK(bind(s, (void *)&end, len) == 0 && listen(s, 8) == 0);
    OK(getsockname(s, (void *)&end, &len) == 0);
    int tipo = 0;
    socklen_t tl = sizeof tipo;
    OK(getsockopt(s, SOL_SOCKET, SO_TYPE, &tipo, &tl) == 0 && tipo == SOCK_STREAM);

    pid_t pid = fork();
    if (pid == 0) {
        int c = accept4(s, 0, 0, SOCK_CLOEXEC);
        close(s);
        size_t total = 0;
        ssize_t k;
        while (total < sizeof b && (k = read(c, b + total, sizeof b - total)) > 0)
            total += k;
        _exit(total != sizeof b || write(c, "pronto", 6) != 6);
    }
    close(s);
    int c = socket(familia, SOCK_STREAM | SOCK_NONBLOCK, 0);
    OK(setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &um, sizeof um) == 0);
    OK(connect(c, (void *)&end, len) == -1 && errno == EINPROGRESS);
    struct pollfd q = {c, POLLOUT, 0};
    int erro = -1;
    tl = sizeof erro;
    OK(poll(&q, 1, 5000) == 1 && getsockopt(c, SOL_SOCKET, SO_ERROR, &erro, &tl) == 0 && erro == 0);
    OK(fcntl(c, F_SETFL, 0) == 0);
    memset(b, 'z', sizeof b);
    OK(write(c, b, sizeof b) == sizeof b);
    int e = epoll_create1(0);
    struct epoll_event ev = {EPOLLIN | EPOLLRDHUP, {.fd = c}}, saiu;
    OK(epoll_ctl(e, EPOLL_CTL_ADD, c, &ev) == 0);
    OK(epoll_wait(e, &saiu, 1, 5000) == 1 && (saiu.events & EPOLLIN));
    OK(recv(c, b, 6, MSG_WAITALL) == 6 && !memcmp(b, "pronto", 6));
    OK(epoll_wait(e, &saiu, 1, 5000) == 1 && (saiu.events & EPOLLRDHUP));
    OK(read(c, b, 1) == 0);
    int st;
    OK(waitpid(pid, &st, 0) == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0);
    close(c);
    close(e);

    c = socket(familia, SOCK_STREAM, 0);
    OK(connect(c, (void *)&end, len) == -1 && errno == ECONNREFUSED);
    struct timeval prazo = {0, 50000};
    OK(setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &prazo, sizeof prazo) == 0);
    close(c);
}

static void udp(void) {
    struct sockaddr_in end = {AF_INET, 0, {htonl(INADDR_LOOPBACK)}}, de;
    socklen_t len = sizeof end, dl = sizeof de;
    int a = socket(AF_INET, SOCK_DGRAM, 0), c = socket(AF_INET, SOCK_DGRAM, 0);
    OK(bind(a, (void *)&end, len) == 0 && getsockname(a, (void *)&end, &len) == 0);
    OK(sendto(c, "ping", 4, 0, (void *)&end, len) == 4);
    OK(recvfrom(a, b, 99, 0, (void *)&de, &dl) == 4 && de.sin_addr.s_addr == end.sin_addr.s_addr);
    OK(sendto(a, "pong", 4, 0, (void *)&de, dl) == 4);
    struct iovec v = {b, 99};
    struct sockaddr_in veio;
    struct msghdr m = {&veio, sizeof veio, &v, 1, 0, 0, 0};
    OK(recvmsg(c, &m, 0) == 4 && veio.sin_port == end.sin_port);
    struct timeval prazo = {0, 50000};
    OK(setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &prazo, sizeof prazo) == 0);
    OK(recv(c, b, 9, 0) == -1 && errno == EAGAIN);
    close(a);
    close(c);
}

static void local(int tipo, const char *nome, int abstrato) {
    struct sockaddr_un end = {AF_UNIX, {0}}, de, meu;
    size_t k = strlen(nome);
    memcpy(end.sun_path + abstrato, nome, k);
    socklen_t len = offsetof(struct sockaddr_un, sun_path) + abstrato + k + !abstrato;
    socklen_t dl = sizeof de;
    int s = socket(AF_UNIX, tipo, 0), c = socket(AF_UNIX, tipo, 0);
    OK(connect(c, (void *)&end, len) == -1 && errno == (abstrato ? ECONNREFUSED : ENOENT));
    close(c);
    c = socket(AF_UNIX, tipo, 0);
    OK(bind(s, (void *)&end, len) == 0);
    if (!abstrato) {
        struct stat st;
        OK(stat(nome, &st) == 0 && S_ISSOCK(st.st_mode));
    }
    int outro = socket(AF_UNIX, tipo, 0);
    OK(bind(outro, (void *)&end, len) == -1 && errno == EADDRINUSE);
    close(outro);
    if (tipo == SOCK_STREAM) {
        OK(listen(s, 1) == 0 && connect(c, (void *)&end, len) == 0);
        int x = accept(s, (void *)&de, &dl);
        OK(x >= 0 && send(c, "u", 1, 0) == 1 && recv(x, b, 9, 0) == 1);
        struct ucred u;
        socklen_t ul = sizeof u;
        OK(getsockopt(x, SOL_SOCKET, SO_PEERCRED, &u, &ul) == 0 && u.pid == getpid() && u.uid == 0);
        dl = sizeof meu;
        OK(getpeername(c, (void *)&meu, &dl) == 0 && !memcmp(meu.sun_path, end.sun_path, abstrato + k));
        close(x);
    } else {
        struct sockaddr_un cli = {AF_UNIX, "cliente"};
        OK(bind(c, (void *)&cli, sizeof cli) == 0);
        OK(sendto(c, "dg", 2, 0, (void *)&end, len) == 2);
        OK(recvfrom(s, b, 99, 0, (void *)&de, &dl) == 2 && !strcmp(de.sun_path, "cliente"));
        OK(sendto(s, "volta", 5, 0, (void *)&de, dl) == 5 && recv(c, b, 99, 0) == 5);
        unlink("cliente");
    }
    close(c);
    close(s);
    if (!abstrato) {
        /* O nó continua depois do close; apagado, o nome fica livre. */
        s = socket(AF_UNIX, tipo, 0);
        OK(bind(s, (void *)&end, len) == -1 && errno == EADDRINUSE);
        OK(unlink(nome) == 0 && bind(s, (void *)&end, len) == 0 && unlink(nome) == 0);
        close(s);
    }
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    const char *pasta = getenv("PASTA") ? getenv("PASTA") : "/tmp";
    OK(chdir(pasta) == 0);
    pares();
    tcp(AF_INET);
    tcp(AF_INET6);
    udp();
    local(SOCK_STREAM, "s.sock", 0);
    local(SOCK_STREAM, "elfo-abstrato", 1);
    local(SOCK_DGRAM, "d.sock", 0);
    struct addrinfo *r = 0;
    OK(getaddrinfo("localhost", "80", 0, &r) == 0 && r);
    if (!falhas)
        puts("rede: tudo certo");
    else
        printf("rede: %d falhas\n", falhas);
    return falhas != 0;
}
