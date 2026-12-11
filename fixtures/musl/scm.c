// SCM_RIGHTS: descritores de vários tipos passando por sockets AF_UNIX.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static int erros;

static void confere(const char *nome, int ok) {
    printf("%s %s%s%s\n", nome, ok ? "ok" : "FALHOU", ok ? "" : ": ", ok ? "" : strerror(errno));
    fflush(stdout);
    erros += !ok;
}

static int manda(int s, const char *texto, const int *fds, int n) {
    char ctl[CMSG_SPACE(sizeof(int) * 8)] = {0};
    struct iovec v = {(void *)texto, strlen(texto)};
    struct msghdr m = {0};
    m.msg_iov = &v;
    m.msg_iovlen = 1;
    if (n) {
        m.msg_control = ctl;
        m.msg_controllen = CMSG_SPACE(sizeof(int) * n);
        struct cmsghdr *c = CMSG_FIRSTHDR(&m);
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
        c->cmsg_len = CMSG_LEN(sizeof(int) * n);
        memcpy(CMSG_DATA(c), fds, sizeof(int) * n);
    }
    return sendmsg(s, &m, 0);
}

static int recebe(int s, char *texto, int cap, int *fds, int *nfds) {
    char ctl[CMSG_SPACE(sizeof(int) * 8)] = {0};
    struct iovec v = {texto, cap - 1};
    struct msghdr m = {0};
    m.msg_iov = &v;
    m.msg_iovlen = 1;
    m.msg_control = ctl;
    m.msg_controllen = sizeof(ctl);
    int r = recvmsg(s, &m, 0);
    texto[r > 0 ? r : 0] = 0;
    *nfds = 0;
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    if (r >= 0 && c && c->cmsg_type == SCM_RIGHTS) {
        *nfds = (c->cmsg_len - CMSG_LEN(0)) / sizeof(int);
        memcpy(fds, CMSG_DATA(c), sizeof(int) * *nfds);
    }
    return r;
}

// O filho abre as coisas, manda, fecha tudo e sai antes de o pai ler.
static void ida(int tipo, const char *rotulo) {
    int s[2], fds[8], n = 0;
    char t[64], nome[64];
    socketpair(AF_UNIX, tipo, 0, s);
    pid_t f = fork();
    if (f == 0) {
        int p[2], q[2];
        pipe(p);
        socketpair(AF_UNIX, SOCK_STREAM, 0, q);
        write(p[1], "do-pipe", 7);
        write(q[1], "do-socket", 9);
        int a = open("/tmp/scm.txt", O_CREAT | O_RDWR | O_TRUNC, 0600);
        write(a, "do-arquivo", 10);
        lseek(a, 3, SEEK_SET);
        int m = memfd_create("passado", 0);
        write(m, "do-memfd", 8);
        int e = eventfd(41, 0);
        int v[5] = {p[0], a, m, e, q[0]};
        _exit(manda(s[1], "primeira", v, 5) != 8 || manda(s[1], "segunda", 0, 0) != 7);
    }
    int st = -1;
    waitpid(f, &st, 0);
    int r = recebe(s[0], t, sizeof(t), fds, &n);
    snprintf(nome, sizeof(nome), "%s_chegou", rotulo);
    confere(nome, st == 0 && r == 8 && !strcmp(t, "primeira") && n == 5);
    if (n == 5) {
        char b[32] = {0};
        snprintf(nome, sizeof(nome), "%s_pipe", rotulo);
        confere(nome, read(fds[0], b, sizeof(b)) == 7 && !strcmp(b, "do-pipe") && read(fds[0], b, 1) == 0);
        memset(b, 0, sizeof(b));
        snprintf(nome, sizeof(nome), "%s_arquivo", rotulo);
        confere(nome, read(fds[1], b, sizeof(b)) == 7 && !strcmp(b, "arquivo"));
        memset(b, 0, sizeof(b));
        snprintf(nome, sizeof(nome), "%s_memfd", rotulo);
        confere(nome, pread(fds[2], b, sizeof(b), 0) == 8 && !strcmp(b, "do-memfd"));
        uint64_t x = 0;
        snprintf(nome, sizeof(nome), "%s_eventfd", rotulo);
        confere(nome, read(fds[3], &x, 8) == 8 && x == 41);
        memset(b, 0, sizeof(b));
        snprintf(nome, sizeof(nome), "%s_socket", rotulo);
        confere(nome, read(fds[4], b, sizeof(b)) == 9 && !strcmp(b, "do-socket") && read(fds[4], b, 1) == 0);
        for (int i = 0; i < 5; i++)
            close(fds[i]);
    }
    r = recebe(s[0], t, sizeof(t), fds, &n);
    snprintf(nome, sizeof(nome), "%s_segunda", rotulo);
    confere(nome, r == 7 && !strcmp(t, "segunda") && n == 0);
    close(s[0]);
    close(s[1]);
}

int main(void) {
    ida(SOCK_STREAM, "stream");
    ida(SOCK_DGRAM, "dgram");
    ida(SOCK_SEQPACKET, "seqpacket");

    // Socket com nome: o servidor passa um socket que escuta (ativação por socket).
    struct sockaddr_un a = {AF_UNIX, "/tmp/scm.sock"};
    int ouve = socket(AF_UNIX, SOCK_STREAM, 0);
    unlink(a.sun_path);
    bind(ouve, (void *)&a, sizeof(a));
    listen(ouve, 4);
    pid_t f = fork();
    if (f == 0) {
        int c = socket(AF_UNIX, SOCK_STREAM, 0), fds[2], n;
        char t[32];
        if (connect(c, (void *)&a, sizeof(a)) || recebe(c, t, sizeof(t), fds, &n) < 0 || n != 1)
            _exit(1);
        // Escreve na saída que o pai mandou.
        _exit(write(fds[0], "pelo-pai", 8) != 8);
    }
    int c = accept(ouve, 0, 0), p[2], st = -1;
    pipe(p);
    int mandou = manda(c, "toma", &p[1], 1);
    close(p[1]);
    char b[32] = {0};
    confere("nomeado", mandou == 4 && read(p[0], b, sizeof(b)) == 8 && !strcmp(b, "pelo-pai") && read(p[0], b, 1) == 0);
    waitpid(f, &st, 0);
    confere("nomeado_filho", st == 0);

    // Quem lê com read() perde os descritores, e eles são fechados.
    int s[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    pipe(p);
    manda(s[1], "x", &p[1], 1);
    close(p[1]);
    char um;
    confere("read_descarta", read(s[0], &um, 1) == 1 && um == 'x' && read(p[0], b, 1) == 0);
    // Socket fechado sem ler: o que ia nele também é fechado.
    pipe(p);
    manda(s[1], "y", &p[1], 1);
    close(p[1]);
    close(s[0]);
    struct pollfd pf = {p[0], POLLIN, 0};
    confere("fecha_sem_ler", poll(&pf, 1, 2000) == 1 && read(p[0], b, 1) == 0);
    return erros;
}
