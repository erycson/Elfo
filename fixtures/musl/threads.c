// Threads: criação, mutex, condição, TLS, detached, futex, sinais por thread, pipe com
// leitor bloqueado, fork e execve de processo com várias threads, exit_group.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <pthread.h>
#include <semaphore.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHECK(c) do { if (!(c)) { printf("FALHOU linha %d: %s (errno %d)\n", __LINE__, #c, errno); \
    exit(1); } } while (0)
#define N 8

static pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
static long contador;
static int prontas;
static __thread int local = 7;
static atomic_int sinal_em;
static __thread int minha_vez;

static void *soma(void *arg) {
    long n = (long)arg;
    CHECK(local == 7);
    local = (int)n;
    for (int i = 0; i < 20000; i++) {
        pthread_mutex_lock(&mutex);
        contador++;
        pthread_mutex_unlock(&mutex);
    }
    CHECK(local == (int)n);
    CHECK(syscall(SYS_gettid) != getpid());
    return (void *)(n * 10);
}

static void *espera_cond(void *arg) {
    (void)arg;
    pthread_mutex_lock(&mutex);
    while (!prontas)
        pthread_cond_wait(&cond, &mutex);
    pthread_mutex_unlock(&mutex);
    return 0;
}

static sem_t semaforo;
static void *solta(void *arg) {
    (void)arg;
    sem_post(&semaforo);
    return 0;
}

static int cano[2];
static void *le_cano(void *arg) {
    char b[16];
    long n = read(cano[0], b, sizeof b);
    CHECK(n == 3 && !memcmp(b, "oi\n", 3));
    return arg;
}

static void trata(int s) {
    (void)s;
    minha_vez = 1;
    atomic_store(&sinal_em, (int)syscall(SYS_gettid));
}

static atomic_int tid_alvo, interrompida;
static void *le_ate_sinal(void *arg) {
    char b;
    atomic_store(&tid_alvo, (int)syscall(SYS_gettid));
    long n = read(cano[0], &b, 1);
    CHECK(n == -1 && errno == EINTR && minha_vez);
    atomic_store(&interrompida, 1);
    return arg;
}

static void *para_sempre(void *arg) {
    (void)arg;
    for (;;)
        pause();
}

static void *gira(void *arg) {
    volatile unsigned long x = 0;
    (void)arg;
    for (;;)
        x++;
}

static int conta_tasks(void) {
    DIR *d = opendir("/proc/self/task");
    CHECK(d);
    int n = 0;
    struct dirent *e;
    while ((e = readdir(d)))
        n += e->d_name[0] != '.';
    closedir(d);
    return n;
}

static long ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void passo(const char *s) {
    printf("%s ok\n", s);
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (argc > 1 && !strcmp(argv[1], "depois-do-exec")) {
        CHECK(conta_tasks() == 1);
        CHECK(syscall(SYS_gettid) == getpid());
        passo("execve");
        return 0;
    }
    pthread_t t[N];
    for (long i = 0; i < N; i++)
        CHECK(!pthread_create(&t[i], 0, soma, (void *)i));
    for (long i = 0; i < N; i++) {
        void *r;
        CHECK(!pthread_join(t[i], &r) && r == (void *)(i * 10));
    }
    CHECK(contador == N * 20000 && local == 7);
    passo("mutex");

    for (int i = 0; i < N; i++)
        CHECK(!pthread_create(&t[i], 0, espera_cond, 0));
    usleep(20000);
    CHECK(conta_tasks() == N + 1);
    pthread_mutex_lock(&mutex);
    prontas = 1;
    pthread_cond_broadcast(&cond);
    pthread_mutex_unlock(&mutex);
    for (int i = 0; i < N; i++)
        CHECK(!pthread_join(t[i], 0));
    passo("cond");

    /* destacadas: a pilha é desmontada pela própria thread */
    pthread_attr_t a;
    pthread_attr_init(&a);
    pthread_attr_setdetachstate(&a, PTHREAD_CREATE_DETACHED);
    CHECK(!sem_init(&semaforo, 0, 0));
    for (int i = 0; i < 200; i++) {
        pthread_t d;
        CHECK(!pthread_create(&d, &a, solta, 0));
        CHECK(!sem_wait(&semaforo));
    }
    passo("destacadas");

    struct timespec prazo;
    clock_gettime(CLOCK_REALTIME, &prazo);
    prazo.tv_nsec += 50000000;
    if (prazo.tv_nsec >= 1000000000) {
        prazo.tv_nsec -= 1000000000;
        prazo.tv_sec++;
    }
    long antes = ms();
    CHECK(sem_timedwait(&semaforo, &prazo) == -1 && errno == ETIMEDOUT);
    CHECK(ms() - antes >= 40);
    passo("prazo");

    CHECK(!pipe(cano));
    CHECK(!pthread_create(&t[0], 0, le_cano, 0));
    usleep(20000);
    /* com um leitor parado, o resto do processo continua usando descritores */
    CHECK(write(cano[1], "oi\n", 3) == 3);
    CHECK(!pthread_join(t[0], 0));
    passo("pipe");

    struct sigaction sa = {0};
    sa.sa_handler = trata;
    sigaction(SIGUSR1, &sa, 0);
    CHECK(!pthread_create(&t[0], 0, le_ate_sinal, 0));
    usleep(20000);
    CHECK(!pthread_kill(t[0], SIGUSR1));
    CHECK(!pthread_join(t[0], 0));
    CHECK(interrompida && atomic_load(&sinal_em) == tid_alvo && !minha_vez);
    passo("tgkill");

    /* fork com outras threads vivas: o filho tem só a sua */
    for (int i = 0; i < 3; i++)
        CHECK(!pthread_create(&t[i], 0, i ? para_sempre : gira, 0));
    for (int i = 0; i < 20; i++) {
        pid_t p = fork();
        CHECK(p >= 0);
        if (!p) {
            if (conta_tasks() != 1 || syscall(SYS_gettid) != getpid())
                _exit(2);
            pthread_t f;
            if (pthread_create(&f, 0, soma, (void *)1) || pthread_join(f, 0))
                _exit(3);
            _exit(0);
        }
        int st;
        CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st) && !WEXITSTATUS(st));
    }
    passo("fork");

    pid_t p = fork();
    CHECK(p >= 0);
    if (!p) {
        pthread_t f;
        pthread_create(&f, 0, gira, 0);
        pthread_create(&f, 0, para_sempre, 0);
        usleep(10000);
        execl(argv[0], argv[0], "depois-do-exec", (char *)0);
        _exit(9);
    }
    int st;
    CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st) && !WEXITSTATUS(st));

    /* exit_group com threads rodando e dormindo */
    passo("fim");
    return 0;
}
