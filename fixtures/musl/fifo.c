// FIFO (mkfifo): encontro do open, EOF, EPIPE, escrita grande entre processos e poll.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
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

static int le_tudo(int fd, char *dest, int max) {
    int n = 0, r;
    while (n < max && (r = read(fd, dest + n, max - n)) > 0) n += r;
    return n;
}

int main(int argc, char **argv) {
    char caminho[256];
    snprintf(caminho, sizeof caminho, "%s/ff", argc > 1 ? argv[1] : "/tmp");
    unlink(caminho);
    confere("mkfifo", mkfifo(caminho, 0640) == 0);
    struct stat st;
    confere("stat", stat(caminho, &st) == 0 && S_ISFIFO(st.st_mode) && (st.st_mode & 0777) == 0640);
    confere("mkfifo_existe", mkfifo(caminho, 0600) == -1 && errno == EEXIST);

    // Escritor sem leitor, sem esperar: ENXIO. Leitor sem esperar abre.
    confere("enxio", open(caminho, O_WRONLY | O_NONBLOCK) == -1 && errno == ENXIO);
    int l = open(caminho, O_RDONLY | O_NONBLOCK);
    confere("leitor_nb", l >= 0);
    char b[64];
    confere("eof_sem_escritor", read(l, b, sizeof b) == 0);
    int e = open(caminho, O_WRONLY);
    confere("escritor_com_leitor", e >= 0);
    confere("vazio_eagain", read(l, b, sizeof b) == -1 && errno == EAGAIN);
    struct stat sf;
    confere("fstat", fstat(e, &sf) == 0 && S_ISFIFO(sf.st_mode));
    confere("escreve", write(e, "abc", 3) == 3 && write(e, "de", 2) == 2);
    int n = -1;
    confere("fionread", ioctl(l, FIONREAD, &n) == 0 && n == 5);
    struct pollfd p = {l, POLLIN, 0};
    confere("poll_in", poll(&p, 1, 0) == 1 && (p.revents & POLLIN));
    confere("le", read(l, b, sizeof b) == 5 && !memcmp(b, "abcde", 5));
    p.revents = 0;
    confere("poll_vazio", poll(&p, 1, 0) == 0);
    close(e);
    confere("eof_apos_fechar", read(l, b, sizeof b) == 0);
    close(l);

    // Sem leitor: EPIPE.
    int a = open(caminho, O_RDWR);
    confere("rdwr", a >= 0);
    confere("rdwr_eco", write(a, "x", 1) == 1 && read(a, b, 1) == 1 && b[0] == 'x');
    int e2 = dup(a);
    close(a);
    close(e2);

    signal(SIGPIPE, SIG_IGN);
    l = open(caminho, O_RDONLY | O_NONBLOCK);
    e = open(caminho, O_WRONLY);
    close(l);
    confere("epipe", write(e, "x", 1) == -1 && errno == EPIPE);
    close(e);

    // Encontro: o filho abre para escrita e o pai (leitor bloqueante) espera por ele.
    pid_t f = fork();
    if (f == 0) {
        usleep(200000);
        int w = open(caminho, O_WRONLY);
        write(w, "do filho", 8);
        close(w);
        _exit(0);
    }
    l = open(caminho, O_RDONLY);
    confere("encontro_leitor", l >= 0);
    n = le_tudo(l, b, sizeof b);
    confere("le_do_filho", n == 8 && !memcmp(b, "do filho", 8));
    close(l);
    waitpid(f, 0, 0);

    // O contrário: o escritor bloqueia até aparecer um leitor, e o dado grande passa inteiro.
    enum { TOTAL = 300000 };
    char *grande = malloc(TOTAL), *volta = malloc(TOTAL);
    for (int i = 0; i < TOTAL; i++) grande[i] = (char)(i * 7 + (i >> 8));
    f = fork();
    if (f == 0) {
        int r = open(caminho, O_RDONLY);
        int got = le_tudo(r, volta, TOTAL);
        _exit(got == TOTAL && !memcmp(volta, grande, TOTAL) ? 0 : 1);
    }
    e = open(caminho, O_WRONLY);
    confere("encontro_escritor", e >= 0);
    int escrito = 0, r;
    while (escrito < TOTAL && (r = write(e, grande + escrito, TOTAL - escrito)) > 0) escrito += r;
    confere("escreve_grande", escrito == TOTAL);
    close(e);
    int ws = 0;
    waitpid(f, &ws, 0);
    confere("grande_integro", WIFEXITED(ws) && WEXITSTATUS(ws) == 0);

    // Não bloqueante cheio: escrita parcial e depois EAGAIN.
    l = open(caminho, O_RDONLY | O_NONBLOCK);
    e = open(caminho, O_WRONLY | O_NONBLOCK);
    int total = 0;
    while ((r = write(e, grande, 4096)) > 0) total += r;
    confere("cheio_eagain", r == -1 && errno == EAGAIN && total == 65536);
    p = (struct pollfd){e, POLLOUT, 0};
    confere("poll_cheio", poll(&p, 1, 0) == 0);
    read(l, volta, 4096);
    p.revents = 0;
    confere("poll_out", poll(&p, 1, 0) == 1 && (p.revents & POLLOUT));
    close(l);
    close(e);

    // Dois leitores e um escritor em processos diferentes: nenhum perde o fim.
    f = fork();
    if (f == 0) {
        int w = open(caminho, O_WRONLY);
        write(w, "fim", 3);
        _exit(0);
    }
    l = open(caminho, O_RDONLY);
    n = le_tudo(l, b, sizeof b);
    confere("filho_sai_sem_fechar", n == 3 && !memcmp(b, "fim", 3));
    waitpid(f, 0, 0);
    close(l);

    confere("unlink", unlink(caminho) == 0);
    printf("fim %d\n", erros);
    return erros != 0;
}
