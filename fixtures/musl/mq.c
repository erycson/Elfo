// Filas de mensagens POSIX: prioridade, bloqueio, tempo limite, notificação, unlink, poll e fork.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <pthread.h>

static int erros;
static void confere(const char *nome, int ok) {
    printf("%s %s", nome, ok ? "ok" : "FALHOU");
    if (!ok) printf(": %s", strerror(errno));
    printf("\n");
    fflush(stdout);
    erros += !ok;
}

static volatile int avisos;
static volatile long valor_visto;
static void thread_aviso(union sigval v) { valor_visto = (long)v.sival_int; avisos++; }

static volatile int sinais;
static void trata(int s) { sinais++; }

int main(void) {
    struct mq_attr at = {.mq_maxmsg = 3, .mq_msgsize = 32};
    confere("ausente", mq_open("/elfo_mq", O_RDWR, 0600, 0) == (mqd_t)-1 && errno == ENOENT);
    mqd_t q = mq_open("/elfo_mq", O_CREAT | O_EXCL | O_RDWR, 0600, &at);
    confere("open", q != (mqd_t)-1);
    confere("excl", mq_open("/elfo_mq", O_CREAT | O_EXCL | O_RDWR, 0600, &at) == (mqd_t)-1 && errno == EEXIST);
    struct mq_attr lido;
    confere("getattr", mq_getattr(q, &lido) == 0 && lido.mq_maxmsg == 3 && lido.mq_msgsize == 32 && lido.mq_curmsgs == 0);

    confere("send1", mq_send(q, "baixa", 6, 1) == 0);
    confere("send2", mq_send(q, "alta", 5, 9) == 0);
    confere("send3", mq_send(q, "media", 6, 5) == 0);
    confere("curmsgs", mq_getattr(q, &lido) == 0 && lido.mq_curmsgs == 3);
    confere("grande", mq_send(q, "x", 33, 0) == -1 && errno == EMSGSIZE);
    char b[32];
    unsigned prio;
    confere("buffer_pequeno", mq_receive(q, b, 8, &prio) == -1 && errno == EMSGSIZE);
    confere("recv_alta", mq_receive(q, b, 32, &prio) == 5 && prio == 9 && !strcmp(b, "alta"));
    confere("recv_media", mq_receive(q, b, 32, &prio) == 6 && prio == 5 && !strcmp(b, "media"));
    confere("recv_baixa", mq_receive(q, b, 32, &prio) == 6 && prio == 1 && !strcmp(b, "baixa"));
    // Mesma prioridade: ordem de chegada.
    mq_send(q, "a", 2, 4);
    mq_send(q, "b", 2, 4);
    mq_receive(q, b, 32, 0);
    confere("fifo_na_prioridade", !strcmp(b, "a"));
    mq_receive(q, b, 32, 0);

    // Tempo limite em fila vazia.
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    t.tv_nsec += 100000000;
    if (t.tv_nsec >= 1000000000) { t.tv_sec++; t.tv_nsec -= 1000000000; }
    confere("timedreceive", mq_timedreceive(q, b, 32, 0, &t) == -1 && errno == ETIMEDOUT);
    // Fila cheia com tempo limite.
    mq_send(q, "1", 2, 0);
    mq_send(q, "2", 2, 0);
    mq_send(q, "3", 2, 0);
    clock_gettime(CLOCK_REALTIME, &t);
    t.tv_nsec += 100000000;
    if (t.tv_nsec >= 1000000000) { t.tv_sec++; t.tv_nsec -= 1000000000; }
    confere("timedsend", mq_timedsend(q, "4", 2, 0, &t) == -1 && errno == ETIMEDOUT);
    mq_receive(q, b, 32, 0);
    mq_receive(q, b, 32, 0);
    mq_receive(q, b, 32, 0);

    // Entre processos: o pai espera, o filho manda.
    pid_t f = fork();
    if (f == 0) {
        usleep(150000);
        mq_send(q, "do filho", 9, 2);
        _exit(0);
    }
    confere("recv_bloqueia", mq_receive(q, b, 32, &prio) == 9 && !strcmp(b, "do filho") && prio == 2);
    waitpid(f, 0, 0);
    // O filho esvazia uma fila cheia que travava o pai.
    mq_send(q, "1", 2, 0);
    mq_send(q, "2", 2, 0);
    mq_send(q, "3", 2, 0);
    f = fork();
    if (f == 0) {
        usleep(150000);
        char c[32];
        mq_receive(q, c, 32, 0);
        _exit(0);
    }
    confere("send_bloqueia", mq_send(q, "4", 2, 0) == 0);
    waitpid(f, 0, 0);
    for (int i = 0; i < 3; i++) mq_receive(q, b, 32, 0);

    // poll
    struct pollfd pf = {q, POLLIN, 0};
    confere("poll_vazio", poll(&pf, 1, 0) == 0);
    mq_send(q, "p", 2, 0);
    confere("poll_cheio", poll(&pf, 1, 0) == 1 && (pf.revents & POLLIN));
    mq_receive(q, b, 32, 0);

    // Notificação por sinal: dispara uma vez, na primeira mensagem de uma fila vazia.
    signal(SIGUSR1, trata);
    struct sigevent sev = {.sigev_notify = SIGEV_SIGNAL, .sigev_signo = SIGUSR1};
    confere("notify", mq_notify(q, &sev) == 0);
    confere("notify_ocupado", mq_notify(q, &sev) == -1 && errno == EBUSY);
    mq_send(q, "n", 2, 0);
    usleep(50000);
    confere("notify_sinal", sinais == 1);
    mq_send(q, "m", 2, 0);
    usleep(50000);
    confere("notify_uma_vez", sinais == 1);
    mq_receive(q, b, 32, 0);
    mq_receive(q, b, 32, 0);

    // Sem bloqueio.
    mqd_t nb = mq_open("/elfo_mq", O_RDWR | O_NONBLOCK, 0, 0);
    confere("nonblock_open", nb != (mqd_t)-1);
    confere("nonblock_vazio", mq_receive(nb, b, 32, 0) == -1 && errno == EAGAIN);
    mq_send(nb, "1", 2, 0);
    mq_send(nb, "2", 2, 0);
    mq_send(nb, "3", 2, 0);
    confere("nonblock_cheio", mq_send(nb, "4", 2, 0) == -1 && errno == EAGAIN);
    mq_close(nb);

    // Somente leitura não escreve.
    mqd_t ro = mq_open("/elfo_mq", O_RDONLY, 0, 0);
    confere("rdonly_send", mq_send(ro, "x", 2, 0) == -1 && errno == EBADF);
    mq_close(ro);

    // unlink: o nome some, o descritor continua valendo, e o nome pode ser reusado.
    confere("unlink", mq_unlink("/elfo_mq") == 0);
    confere("unlink_de_novo", mq_unlink("/elfo_mq") == -1 && errno == ENOENT);
    confere("apos_unlink", mq_receive(q, b, 32, 0) == 2 && !strcmp(b, "1"));
    mqd_t novo = mq_open("/elfo_mq", O_CREAT | O_RDWR, 0600, 0);
    confere("nome_reusado", novo != (mqd_t)-1 && mq_getattr(novo, &lido) == 0 && lido.mq_curmsgs == 0 && lido.mq_maxmsg == 10);
    mq_close(novo);
    mq_unlink("/elfo_mq");
    // SIGEV_THREAD: a função roda numa thread nova, uma vez, com o valor do pedido.
    mqd_t nt = mq_open("/elfo_mq_t", O_CREAT | O_RDWR, 0600, &at);
    struct sigevent st = {.sigev_notify = SIGEV_THREAD, .sigev_notify_function = thread_aviso};
    st.sigev_value.sival_int = 77;
    confere("notify_thread", mq_notify(nt, &st) == 0);
    mq_send(nt, "x", 2, 0);
    for (int i = 0; i < 200 && !avisos; i++) usleep(10000);
    confere("thread_chamada", avisos == 1 && valor_visto == 77);
    mq_send(nt, "y", 2, 0);
    usleep(50000);
    confere("thread_uma_vez", avisos == 1);
    // Outro processo manda a mensagem: o aviso chega ao registrante.
    mq_receive(nt, b, 32, 0);
    mq_receive(nt, b, 32, 0);
    avisos = 0;
    confere("notify_thread2", mq_notify(nt, &st) == 0);
    pid_t filho_mq = fork();
    if (filho_mq == 0) { mq_send(nt, "z", 2, 0); _exit(0); }
    for (int i = 0; i < 300 && !avisos; i++) usleep(10000);
    confere("thread_de_outro_processo", avisos == 1 && valor_visto == 77);
    waitpid(filho_mq, 0, 0);
    // Cancelar libera a thread sem chamar a função.
    mq_receive(nt, b, 32, 0);
    avisos = 0;
    confere("notify_thread3", mq_notify(nt, &st) == 0);
    confere("cancela", mq_notify(nt, 0) == 0);
    usleep(50000);
    confere("cancelada_sem_chamada", avisos == 0);
    mq_close(nt);
    mq_unlink("/elfo_mq_t");
    confere("close", mq_close(q) == 0);
    confere("close_de_novo", mq_close(q) == -1 && errno == EBADF);
    printf("fim %d\n", erros);
    return erros != 0;
}
