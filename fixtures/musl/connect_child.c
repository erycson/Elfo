// connect não bloqueante num processo filho, depois de o pai ter usado um.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

static int erros;
static void confere(const char *nome, int ok) {
    printf("%s %s", nome, ok ? "ok" : "FALHOU");
    if (!ok) printf(": %s", strerror(errno));
    printf("\n");
    fflush(stdout);
    erros += !ok;
}

// Conecta sem bloquear e espera a conclusão pelo poll; devolve o SO_ERROR (ou -1 se não houve).
static int conecta(struct sockaddr_in *a, int *era_andamento) {
    int c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    int r = connect(c, (void *)a, sizeof *a);
    *era_andamento = r == -1 && errno == EINPROGRESS;
    if (r == -1 && errno != EINPROGRESS) return -1;
    struct pollfd p = {.fd = c, .events = POLLOUT};
    if (poll(&p, 1, 3000) != 1) return -2;
    int e = -3;
    socklen_t l = sizeof e;
    getsockopt(c, SOL_SOCKET, SO_ERROR, &e, &l);
    // Já conectado: um segundo connect diz EISCONN.
    int dnv = connect(c, (void *)a, sizeof *a);
    if (e == 0 && !(dnv == -1 && errno == EISCONN)) e = -4;
    char b[4];
    struct pollfd q = {.fd = c, .events = POLLIN};
    if (e == 0 && (poll(&q, 1, 3000) != 1 || recv(c, b, 3, 0) != 3)) e = -5;
    close(c);
    return e;
}

int main(void) {
    struct sockaddr_in a = {0};
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int l = socket(AF_INET, SOCK_STREAM, 0);
    bind(l, (void *)&a, sizeof a);
    listen(l, 16);
    socklen_t n = sizeof a;
    getsockname(l, (void *)&a, &n);
    // Aceita conexões e responde "ok\n" a cada uma, num processo à parte.
    pid_t srv = fork();
    if (srv == 0) {
        for (;;) {
            int c = accept(l, 0, 0);
            if (c < 0) _exit(0);
            send(c, "ok\n", 3, 0);
            close(c);
        }
    }
    int andamento;
    confere("pai", conecta(&a, &andamento) == 0);
    pid_t f = fork();
    if (f == 0) {
        int ok = conecta(&a, &andamento) == 0;
        int ok2 = conecta(&a, &andamento) == 0;
        _exit(ok && ok2 ? 0 : 1);
    }
    int s = 0;
    waitpid(f, &s, 0);
    confere("filho", s == 0);
    // Recusa: porta fechada devolve ECONNREFUSED pelo SO_ERROR.
    struct sockaddr_in z = a;
    int t = socket(AF_INET, SOCK_STREAM, 0);
    bind(t, (void *)&(struct sockaddr_in){.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)}, sizeof z);
    socklen_t zl = sizeof z;
    getsockname(t, (void *)&z, &zl);
    close(t);
    int e = conecta(&z, &andamento);
    confere("recusado", e == ECONNREFUSED);
    kill(srv, 9);
    printf("fim %d\n", erros);
    return erros != 0;
}
