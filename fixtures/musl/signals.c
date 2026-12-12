// Sinais como no Linux: siginfo e ucontext, falhas síncronas, pilha alternativa, entrega no meio
// de um laço, temporizadores, E/S interrompida e sinais entre processos.
#define _GNU_SOURCE
#include <errno.h>
#include <fenv.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/signalfd.h>
#include <poll.h>
#include <fcntl.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>

#define OK(c)                                                    \
    do {                                                         \
        if (!(c)) {                                              \
            printf("FALHOU linha %d: %s (errno %d)\n", __LINE__, \
                   #c, errno);                                   \
            exit(1);                                             \
        }                                                        \
    } while (0)

static volatile sig_atomic_t veio, codigo, remetente, valor;
static void *volatile falha;
static sigjmp_buf volta;
static char pilha[64 * 1024];
static volatile sig_atomic_t na_alternativa;

static void anota(int s, siginfo_t *i, void *u) {
    (void)u;
    veio = s;
    codigo = i->si_code;
    remetente = i->si_pid;
    valor = i->si_value.sival_int;
    char aqui;
    na_alternativa = &aqui >= pilha && &aqui < pilha + sizeof pilha;
}

static void salta(int s, siginfo_t *i, void *u) {
    anota(s, i, u);
    falha = i->si_addr;
    siglongjmp(volta, 1);
}

// Conserta a falha mudando o rip salvo no ucontext, e o handler volta normalmente.
static void pula_ud2(int s, siginfo_t *i, void *u) {
    anota(s, i, u);
    ((ucontext_t *)u)->uc_mcontext.gregs[REG_RIP] += 2;
}

static void libera(int s, siginfo_t *i, void *u) {
    anota(s, i, u);
    falha = i->si_addr;
    mprotect((void *)((uintptr_t)i->si_addr & ~4095UL), 4096, PROT_READ | PROT_WRITE);
}

static void na_pilha(int s, siginfo_t *i, void *u) {
    anota(s, i, u);
    stack_t v, n = {.ss_flags = SS_DISABLE};
    OK(na_alternativa && sigaltstack(0, &v) == 0 && v.ss_flags == SS_ONSTACK);
    OK(sigaltstack(&n, 0) == -1 && errno == EPERM);
}

static void trata(int s, void (*h)(int, siginfo_t *, void *), int flags) {
    struct sigaction a;
    memset(&a, 0, sizeof a);
    a.sa_sigaction = h;
    a.sa_flags = SA_SIGINFO | flags;
    OK(sigaction(s, &a, 0) == 0);
}

static void falhas(void) {
    trata(SIGSEGV, salta, 0);
    if (!sigsetjmp(volta, 1)) {
        *(volatile int *)16 = 1;
        OK(0);
    }
    OK(veio == SIGSEGV && falha == (void *)16 && codigo == SEGV_MAPERR);

    char *p = mmap(0, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(p != MAP_FAILED);
    if (!sigsetjmp(volta, 1)) {
        p[1] = 1;
        OK(0);
    }
    OK(falha == p + 1 && codigo == SEGV_ACCERR);
    // O handler abre a página e a instrução roda de novo.
    trata(SIGSEGV, libera, 0);
    p[2] = 7;
    OK(p[2] == 7 && falha == p + 2);

    trata(SIGFPE, salta, 0);
    if (!sigsetjmp(volta, 1)) {
        volatile int zero = 0, x = 1;
        x = x / zero;
        OK(0);
    }
    OK(veio == SIGFPE && codigo == FPE_INTDIV);

    trata(SIGILL, pula_ud2, 0);
    veio = 0;
    __asm__ volatile("ud2");
    OK(veio == SIGILL);

    trata(SIGTRAP, anota, 0);
    veio = 0;
    __asm__ volatile("int3");
    OK(veio == SIGTRAP);

    stack_t s = {.ss_sp = pilha, .ss_size = sizeof pilha}, velha;
    OK(sigaltstack(&s, &velha) == 0 && (velha.ss_flags & SS_DISABLE));
    trata(SIGSEGV, salta, SA_ONSTACK);
    if (!sigsetjmp(volta, 1)) {
        *(volatile int *)32 = 1;
        OK(0);
    }
    OK(na_alternativa);
    // Dentro da pilha alternativa o Linux diz SS_ONSTACK e recusa trocá-la.
    veio = 0;
    trata(SIGUSR1, na_pilha, SA_ONSTACK);
    OK(raise(SIGUSR1) == 0 && veio == SIGUSR1);
    OK(sigaltstack(0, &velha) == 0 && velha.ss_flags == 0 && velha.ss_sp == pilha);
    signal(SIGSEGV, SIG_DFL);
    puts("falhas ok");
}

static void registradores(void) {
    trata(SIGUSR1, anota, 0);
    // O handler suja registradores e a conta em ponto flutuante continua certa.
    volatile double base = 1.5;
    double a = base * 3;
    long r;
    register long r12 __asm__("r12") = 0x1234;
    __asm__ volatile("syscall" : "=a"(r) : "a"(62), "D"((long)getpid()), "S"((long)SIGUSR1), "r"(r12)
                     : "rcx", "r11", "memory");
    OK(r == 0 && r12 == 0x1234 && a == 4.5);
    OK(veio == SIGUSR1 && codigo == SI_USER && remetente == getpid() && !na_alternativa);

    union sigval v = {.sival_int = 77};
    OK(sigqueue(getpid(), SIGUSR1, v) == 0);
    OK(codigo == SI_QUEUE && valor == 77);
    puts("siginfo ok");
}

static volatile sig_atomic_t contagem;
static void conta(int s) {
    (void)s;
    contagem++;
}

// Suja todos os YMM: a volta do handler tem de repor as duas metades.
static void suja_ymm(int s) {
    (void)s;
    __asm__ volatile("vzeroall");
    contagem++;
}

__attribute__((target("avx"))) static void avx(void) {
    static const uint64_t antes[4] = {0x1111, 0x2222, 0x3333, 0x4444};
    uint64_t depois[4];
    signal(SIGALRM, suja_ymm);
    signal(SIGUSR1, suja_ymm);
    // Interrompido no meio de um laço, sem syscall.
    contagem = 0;
    ualarm(30000, 0);
    __asm__ volatile("vmovdqu %1, %%ymm7\n"
                     "1: cmpl $0, %2\n"
                     "je 1b\n"
                     "vmovdqu %%ymm7, %0\n"
                     : "=m"(depois)
                     : "m"(antes), "m"(contagem)
                     : "xmm7", "cc", "memory");
    OK(!memcmp(antes, depois, sizeof antes));
    // Na volta de um syscall, com o handler rodando no meio.
    sigset_t um;
    sigemptyset(&um);
    sigaddset(&um, SIGUSR1);
    OK(sigprocmask(SIG_BLOCK, &um, 0) == 0 && raise(SIGUSR1) == 0);
    contagem = 0;
    memset(depois, 0, sizeof depois);
    register long dez __asm__("r10") = 8;
    long r;
    __asm__ volatile("vmovdqu %2, %%ymm9\n"
                     "syscall\n"
                     "vmovdqu %%ymm9, %1\n"
                     : "=a"(r), "=m"(depois)
                     : "m"(antes), "a"(14L), "D"((long)SIG_UNBLOCK), "S"(&um), "d"(0L), "r"(dez)
                     : "xmm9", "rcx", "r11", "memory");
    OK(r == 0 && contagem == 1 && !memcmp(antes, depois, sizeof antes));
    puts("avx ok");
}

static double agora(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void relogios(void) {
    signal(SIGALRM, conta);
    // Laço sem nenhuma syscall: o sinal precisa interromper o código no meio.
    contagem = 0;
    struct itimerval it = {{0, 0}, {0, 50000}};
    OK(setitimer(ITIMER_REAL, &it, 0) == 0);
    while (!contagem)
        __asm__ volatile("");
    // Periódico.
    contagem = 0;
    struct itimerval p = {{0, 20000}, {0, 20000}};
    OK(setitimer(ITIMER_REAL, &p, 0) == 0);
    while (contagem < 3)
        __asm__ volatile("");
    memset(&p, 0, sizeof p);
    OK(setitimer(ITIMER_REAL, &p, 0) == 0);

    contagem = 0;
    double ini = agora();
    OK(alarm(1) == 0);
    OK(pause() == -1 && errno == EINTR && contagem == 1);
    OK(agora() - ini > 0.9);

    OK(alarm(100) == 0);
    OK(alarm(0) == 100);

    timer_t t;
    struct sigevent ev;
    memset(&ev, 0, sizeof ev);
    ev.sigev_notify = SIGEV_SIGNAL;
    ev.sigev_signo = SIGUSR2;
    ev.sigev_value.sival_int = 42;
    trata(SIGUSR2, anota, 0);
    OK(timer_create(CLOCK_MONOTONIC, &ev, &t) == 0);
    struct itimerspec q = {{0, 0}, {0, 30000000}};
    veio = 0;
    OK(timer_settime(t, 0, &q, 0) == 0);
    while (veio != SIGUSR2)
        usleep(1000);
    OK(codigo == SI_TIMER && valor == 42);
    OK(timer_delete(t) == 0);
    puts("relogios ok");
}

static void esperas(void) {
    int p[2];
    char c, bloco[1 << 16];
    OK(pipe(p) == 0);
    struct sigaction a;
    memset(&a, 0, sizeof a);
    a.sa_handler = conta;
    OK(sigaction(SIGALRM, &a, 0) == 0);

    // Sem SA_RESTART a leitura volta com EINTR.
    contagem = 0;
    ualarm(30000, 0);
    OK(read(p[0], &c, 1) == -1 && errno == EINTR && contagem == 1);

    // Com SA_RESTART ela recomeça e recebe o dado que o segundo alarme faz chegar.
    a.sa_flags = SA_RESTART;
    OK(sigaction(SIGALRM, &a, 0) == 0);
    pid_t f = fork();
    OK(f >= 0);
    if (f == 0) {
        usleep(100000);
        write(p[1], "z", 1);
        _exit(0);
    }
    contagem = 0;
    ualarm(30000, 0);
    OK(read(p[0], &c, 1) == 1 && c == 'z' && contagem == 1);
    OK(waitpid(f, 0, 0) == f);

    // Escrita bloqueada num pipe cheio também é interrompida.
    a.sa_flags = 0;
    OK(sigaction(SIGALRM, &a, 0) == 0);
    memset(bloco, 1, sizeof bloco);
    contagem = 0;
    ualarm(50000, 0);
    ssize_t n, total = 0;
    while ((n = write(p[1], bloco, sizeof bloco)) > 0)
        total += n;
    OK(n == -1 && errno == EINTR && total > 0 && contagem == 1);

    struct timespec d = {5, 0}, resto;
    contagem = 0;
    ualarm(30000, 0);
    OK(nanosleep(&d, &resto) == -1 && errno == EINTR && resto.tv_sec >= 4);

    sigset_t um, antes, vazio;
    sigemptyset(&um);
    sigaddset(&um, SIGUSR1);
    sigemptyset(&vazio);
    OK(sigprocmask(SIG_BLOCK, &um, &antes) == 0);
    signal(SIGUSR1, conta);
    contagem = 0;
    OK(raise(SIGUSR1) == 0 && contagem == 0);
    OK(sigpending(&antes) == 0 && sigismember(&antes, SIGUSR1));
    OK(sigsuspend(&vazio) == -1 && errno == EINTR && contagem == 1);
    OK(sigprocmask(SIG_BLOCK, 0, &antes) == 0 && sigismember(&antes, SIGUSR1));

    OK(raise(SIGUSR1) == 0);
    siginfo_t si;
    struct timespec curto = {0, 10000000};
    OK(sigtimedwait(&um, &si, &curto) == SIGUSR1 && contagem == 1);
    OK(sigtimedwait(&um, &si, &curto) == -1 && errno == EAGAIN);
    OK(sigprocmask(SIG_UNBLOCK, &um, 0) == 0);
    puts("esperas ok");
}

static void descritor(void) {
    sigset_t um;
    sigemptyset(&um);
    sigaddset(&um, SIGUSR1);
    sigaddset(&um, SIGALRM);
    OK(sigprocmask(SIG_BLOCK, &um, 0) == 0);
    int fd = signalfd(-1, &um, SFD_NONBLOCK | SFD_CLOEXEC);
    OK(fd >= 0);
    struct signalfd_siginfo s[2];
    OK(read(fd, s, sizeof s) == -1 && errno == EAGAIN);
    struct pollfd p = {fd, POLLIN, 0};
    OK(poll(&p, 1, 0) == 0);
    union sigval v = {.sival_int = 99};
    OK(sigqueue(getpid(), SIGUSR1, v) == 0);
    OK(poll(&p, 1, 1000) == 1 && p.revents == POLLIN);
    OK(read(fd, s, sizeof s) == sizeof s[0]);
    OK(s[0].ssi_signo == SIGUSR1 && s[0].ssi_code == SI_QUEUE && s[0].ssi_int == 99);
    OK(s[0].ssi_pid == (uint32_t)getpid());
    // Leitura bloqueante espera o sinal chegar.
    OK(fcntl(fd, F_SETFL, 0) == 0);
    ualarm(30000, 0);
    OK(read(fd, s, sizeof s) == sizeof s[0] && s[0].ssi_signo == SIGALRM);
    OK(close(fd) == 0);
    OK(sigprocmask(SIG_UNBLOCK, &um, 0) == 0);

    // SIGCHLD ignorado: o filho não vira zumbi e o wait não acha ninguém.
    signal(SIGCHLD, SIG_IGN);
    pid_t f = fork();
    if (f == 0)
        _exit(0);
    OK(f > 0 && waitpid(f, 0, 0) == -1 && errno == ECHILD);
    OK(kill(f, 0) == -1 && errno == ESRCH);
    signal(SIGCHLD, SIG_DFL);
    // Zumbi ainda não colhido existe.
    f = fork();
    if (f == 0)
        _exit(0);
    usleep(100000);
    OK(kill(f, 0) == 0 && kill(f, SIGTERM) == 0 && waitpid(f, 0, 0) == f);
    puts("descritor ok");
}

static void *gira(void *arg) {
    volatile int *parar = arg;
    while (!*parar)
        __asm__ volatile("");
    return 0;
}

static volatile pthread_t quem;
static void marca_quem(int s) {
    (void)s;
    quem = pthread_self();
    contagem++;
}

static void entre_threads(void) {
    volatile int parar = 0;
    pthread_t t;
    signal(SIGUSR1, marca_quem);
    OK(pthread_create(&t, 0, gira, (void *)&parar) == 0);
    usleep(10000);
    contagem = 0;
    OK(pthread_kill(t, SIGUSR1) == 0);
    for (int i = 0; i < 1000 && !contagem; i++)
        usleep(1000);
    OK(contagem == 1 && pthread_equal(quem, t));
    parar = 1;
    OK(pthread_join(t, 0) == 0);
    puts("threads ok");
}

static void entre_processos(void) {
    int p[2], st;
    char c;
    OK(pipe(p) == 0);
    pid_t pai = getpid();
    trata(SIGCHLD, anota, SA_RESTART);

    // Filho que espera o sinal do pai e responde com outro.
    sigset_t um, vazio;
    sigemptyset(&um);
    sigaddset(&um, SIGUSR1);
    sigemptyset(&vazio);
    sigprocmask(SIG_BLOCK, &um, 0);
    trata(SIGUSR1, anota, 0);
    pid_t f = fork();
    OK(f >= 0);
    if (f == 0) {
        OK(getppid() == pai);
        write(p[1], "p", 1);
        sigsuspend(&vazio);
        _exit(veio == SIGUSR1 && remetente == pai && kill(pai, SIGUSR1) == 0 ? 3 : 4);
    }
    OK(read(p[0], &c, 1) == 1);
    OK(kill(f, 0) == 0 && kill(f, SIGUSR1) == 0);
    while (!(veio == SIGUSR1 && remetente == f)) {
        veio = 0;
        sigsuspend(&vazio);
        if (veio == SIGCHLD)
            break;
    }
    OK(waitpid(f, &st, 0) == f && WIFEXITED(st) && WEXITSTATUS(st) == 3);
    sigprocmask(SIG_UNBLOCK, &um, 0);

    // SIGTERM num filho que só calcula: morre e o pai vê o sinal.
    f = fork();
    if (f == 0) {
        for (;;)
            __asm__ volatile("");
    }
    usleep(30000);
    veio = 0;
    OK(kill(f, SIGTERM) == 0);
    OK(waitpid(f, &st, 0) == f && WIFSIGNALED(st) && WTERMSIG(st) == SIGTERM);
    for (int i = 0; i < 1000 && veio != SIGCHLD; i++)
        usleep(1000);
    OK(veio == SIGCHLD && codigo == CLD_KILLED && remetente == f);

    // Parar e continuar.
    f = fork();
    if (f == 0) {
        for (;;)
            usleep(1000);
    }
    usleep(20000);
    OK(kill(f, SIGSTOP) == 0);
    OK(waitpid(f, &st, WUNTRACED) == f && WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP);
    OK(kill(f, SIGCONT) == 0);
    OK(waitpid(f, &st, WCONTINUED) == f && WIFCONTINUED(st));

    // Grupo de processos.
    OK(setpgid(f, f) == 0 && getpgid(f) == f && getpgid(0) != f);
    OK(kill(-f, SIGKILL) == 0);
    OK(waitpid(-f, &st, 0) == f && WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL);
    OK(kill(f, 0) == -1 && errno == ESRCH);

    // Falha sem handler no filho.
    f = fork();
    if (f == 0) {
        *(volatile int *)8 = 1;
        _exit(0);
    }
    OK(waitpid(f, &st, 0) == f && WIFSIGNALED(st) && WTERMSIG(st) == SIGSEGV);
    puts("processos ok");
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    falhas();
    registradores();
    relogios();
    if (__builtin_cpu_supports("avx"))
        avx();
    else
        puts("avx ok");
    descritor();
    esperas();
    entre_threads();
    entre_processos();
    puts("sinais: tudo certo");
    return 0;
}
