// Travas de arquivo: fcntl (POSIX e OFD) e flock, entre processos do fork.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/wait.h>
#include <unistd.h>

#define OK(c)                                                              \
    do {                                                                   \
        if (!(c)) {                                                        \
            printf("falhou linha %d: %s (errno %d)\n", __LINE__, #c, errno); \
            fflush(stdout);                                                \
            _exit(1);                                                      \
        }                                                                  \
    } while (0)

static int trava(int fd, int cmd, int tipo, off_t ini, off_t n) {
    struct flock f = {.l_type = tipo, .l_whence = SEEK_SET, .l_start = ini, .l_len = n};
    return fcntl(fd, cmd, &f);
}

// Roda `corpo` num filho e exige que ele termine bem.
#define FILHO(...)                                          \
    do {                                                    \
        pid_t p_ = fork();                                  \
        OK(p_ >= 0);                                        \
        if (p_ == 0) {                                      \
            __VA_ARGS__;                                    \
            _exit(0);                                       \
        }                                                   \
        int s_;                                             \
        OK(waitpid(p_, &s_, 0) == p_ && s_ == 0);           \
    } while (0)

static int abre(const char *caminho) {
    int fd = open(caminho, O_RDWR | O_CREAT, 0644);
    OK(fd >= 0);
    return fd;
}

static void nada(int s) { (void)s; }

static void testa(const char *arq, const char *outro) {
    int fd = abre(arq), b = abre(outro);
    pid_t pai = getpid();

    // POSIX: do processo; o filho não herda e vê o conflito com o pid do pai.
    OK(trava(fd, F_SETLK, F_WRLCK, 0, 100) == 0);
    FILHO({
        OK(trava(fd, F_SETLK, F_RDLCK, 50, 10) == -1 && errno == EAGAIN);
        struct flock f = {.l_type = F_WRLCK, .l_start = 0, .l_len = 0};
        OK(fcntl(fd, F_GETLK, &f) == 0 && f.l_type == F_WRLCK && f.l_pid == pai);
        OK(f.l_start == 0 && f.l_len == 100);
        OK(trava(fd, F_SETLK, F_WRLCK, 100, 0) == 0);
    });
    // Mudar o meio parte o trecho.
    OK(trava(fd, F_SETLK, F_RDLCK, 40, 20) == 0);
    FILHO({
        OK(trava(fd, F_SETLK, F_RDLCK, 40, 20) == 0);
        OK(trava(fd, F_SETLK, F_RDLCK, 39, 1) == -1);
        OK(trava(fd, F_SETLK, F_RDLCK, 60, 1) == -1);
    });
    // Fechar qualquer descritor do arquivo solta tudo do processo.
    int outra = abre(arq);
    OK(close(outra) == 0);
    FILHO(OK(trava(fd, F_SETLK, F_WRLCK, 0, 0) == 0));

    // F_SETLKW espera o outro soltar; sinal sem SA_RESTART interrompe.
    int cano[2];
    char c = 0;
    OK(pipe(cano) == 0);
    pid_t f = fork();
    if (f == 0) {
        OK(trava(fd, F_SETLK, F_WRLCK, 0, 10) == 0);
        OK(write(cano[1], "x", 1) == 1);
        usleep(200000);
        _exit(0);
    }
    OK(read(cano[0], &c, 1) == 1);
    struct sigaction a = {.sa_handler = nada};
    sigaction(SIGALRM, &a, 0);
    ualarm(30000, 0);
    OK(trava(fd, F_SETLKW, F_WRLCK, 0, 10) == -1 && errno == EINTR);
    OK(trava(fd, F_SETLKW, F_WRLCK, 0, 10) == 0);
    OK(waitpid(f, 0, 0) == f);
    OK(trava(fd, F_SETLK, F_UNLCK, 0, 0) == 0);

    // Dois processos esperando um pelo outro: EDEADLK.
    OK(trava(fd, F_SETLK, F_WRLCK, 0, 1) == 0);
    f = fork();
    if (f == 0) {
        OK(trava(fd, F_SETLK, F_WRLCK, 1, 1) == 0);
        OK(write(cano[1], "x", 1) == 1);
        OK(trava(fd, F_SETLKW, F_WRLCK, 0, 1) == 0);
        _exit(0);
    }
    OK(read(cano[0], &c, 1) == 1);
    usleep(100000);
    OK(trava(fd, F_SETLKW, F_WRLCK, 1, 1) == -1 && errno == EDEADLK);
    OK(trava(fd, F_SETLK, F_UNLCK, 0, 1) == 0);
    int s;
    OK(waitpid(f, &s, 0) == f && s == 0);

    // OFD: da descrição aberta; o filho a divide, outra abertura conflita.
    OK(trava(fd, F_OFD_SETLK, F_WRLCK, 0, 10) == 0);
    FILHO({
        OK(trava(fd, F_OFD_SETLK, F_WRLCK, 0, 10) == 0);
        int meu = abre(arq);
        OK(trava(meu, F_OFD_SETLK, F_RDLCK, 0, 1) == -1 && errno == EAGAIN);
        struct flock g = {.l_type = F_RDLCK, .l_len = 1};
        OK(fcntl(meu, F_OFD_GETLK, &g) == 0 && g.l_pid == -1 && g.l_len == 10);
    });
    OK(close(fd) == 0);
    fd = abre(arq);
    OK(trava(fd, F_OFD_SETLK, F_WRLCK, 0, 0) == 0);
    OK(trava(fd, F_OFD_SETLK, F_UNLCK, 0, 0) == 0);

    // flock: da descrição; o filho segura mesmo depois de o pai fechar.
    OK(flock(fd, LOCK_EX) == 0);
    FILHO({
        int meu = abre(arq);
        OK(flock(meu, LOCK_SH | LOCK_NB) == -1 && errno == EWOULDBLOCK);
    });
    int volta[2];
    OK(pipe(volta) == 0);
    f = fork();
    if (f == 0) {
        OK(read(volta[0], &c, 1) == 1);
        _exit(0);
    }
    OK(close(fd) == 0);
    fd = abre(arq);
    OK(flock(fd, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK);
    OK(write(volta[1], "x", 1) == 1);
    OK(flock(fd, LOCK_EX) == 0);
    OK(waitpid(f, 0, 0) == f);
    // flock e fcntl não se enxergam.
    OK(trava(b, F_SETLK, F_WRLCK, 0, 0) == 0);
    OK(flock(b, LOCK_EX | LOCK_NB) == 0);
    // Processo morto não segura nada.
    OK(flock(fd, LOCK_UN) == 0);
    f = fork();
    if (f == 0) {
        int meu = abre(arq);
        OK(flock(meu, LOCK_EX) == 0);
        OK(trava(meu, F_SETLK, F_WRLCK, 0, 0) == 0);
        OK(write(cano[1], "x", 1) == 1);
        pause();
    }
    OK(read(cano[0], &c, 1) == 1);
    OK(kill(f, SIGKILL) == 0);
    OK(waitpid(f, 0, 0) == f);
    OK(flock(fd, LOCK_EX | LOCK_NB) == 0);
    OK(trava(fd, F_SETLK, F_WRLCK, 0, 0) == 0);
    close(fd);
    close(b);
    unlink(arq);
    unlink(outro);
}

int main(int argc, char **argv) {
    const char *dir = argc > 1 ? argv[1] : "/tmp";
    char a[256], b[256];
    snprintf(a, sizeof a, "%s/travas-a-%d", dir, getpid());
    snprintf(b, sizeof b, "%s/travas-b-%d", dir, getpid());
    testa(a, b);
    puts("travas ok");
    return 0;
}
