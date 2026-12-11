// Degrau 11: fork, vfork, clone, wait, pipe, execve, shebang, posix_spawn.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
static int falhas;
#define OK(c) do { if (!(c)) { falhas++; printf("FALHOU %s:%d errno=%d\n", #c, __LINE__, errno); fflush(stdout); } } while (0)

static int global = 1;
static __thread int local_tls = 7;

static int espera(pid_t p) {
    int st = 0;
    OK(waitpid(p, &st, 0) == p);
    return st;
}

static void memoria(void) {
    int *priv_ = mmap(0, 1 << 16, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int *comp = mmap(0, 1 << 16, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    char *heap = malloc(100);
    int pilha = 5;
    strcpy(heap, "pai");
    priv_[0] = 10;
    comp[0] = 20;
    pid_t meu = getpid();
    pid_t p = fork();
    OK(p >= 0);
    if (p == 0) {
        OK(getpid() != meu && getppid() == meu);
        OK(global == 1 && pilha == 5 && local_tls == 7 && priv_[0] == 10 && comp[0] == 20);
        global = 2;
        pilha = 6;
        local_tls = 8;
        priv_[0] = 11;
        comp[0] = 21;
        strcpy(heap, "filho");
        char *n = malloc(1 << 20);
        memset(n, 1, 1 << 20);
        _exit(falhas ? 99 : 3);
    }
    int st = espera(p);
    OK(WIFEXITED(st) && WEXITSTATUS(st) == 3);
    OK(global == 1 && pilha == 5 && local_tls == 7 && priv_[0] == 10 && comp[0] == 21);
    OK(strcmp(heap, "pai") == 0);
    OK(waitpid(-1, &st, 0) == -1 && errno == ECHILD);
}

static void canos(void) {
    int f[2];
    OK(pipe(f) == 0);
    struct stat s;
    OK(fstat(f[0], &s) == 0 && S_ISFIFO(s.st_mode));
    pid_t p = fork();
    if (p == 0) {
        close(f[0]);
        // mais que a capacidade do pipe: o pai precisa ir lendo
        char b[4096];
        memset(b, 'x', sizeof b);
        for (int i = 0; i < 100; i++)
            if (write(f[1], b, sizeof b) != sizeof b) _exit(1);
        _exit(0);
    }
    close(f[1]);
    long total = 0;
    char b[1000];
    ssize_t n;
    while ((n = read(f[0], b, sizeof b)) > 0) total += n;
    OK(n == 0 && total == 409600);
    close(f[0]);
    OK(espera(p) == 0);

    // sem leitor: SIGPIPE mata; ignorado, devolve EPIPE
    OK(pipe(f) == 0);
    close(f[0]);
    p = fork();
    if (p == 0) {
        write(f[1], "a", 1);
        _exit(0);
    }
    int st = espera(p);
    OK(WIFSIGNALED(st) && WTERMSIG(st) == SIGPIPE);
    signal(SIGPIPE, SIG_IGN);
    OK(write(f[1], "a", 1) == -1 && errno == EPIPE);
    signal(SIGPIPE, SIG_DFL);
    close(f[1]);

    OK(pipe2(f, O_NONBLOCK | O_CLOEXEC) == 0);
    OK(read(f[0], b, 1) == -1 && errno == EAGAIN);
    OK(fcntl(f[0], F_GETFD) == FD_CLOEXEC);
    OK(fcntl(f[0], F_SETFD, 0) == 0 && fcntl(f[0], F_GETFD) == 0);
    close(f[0]);
    close(f[1]);
}

static void esperas(void) {
    pid_t a = fork();
    if (a == 0) { usleep(200000); _exit(1); }
    int st;
    OK(waitpid(a, &st, WNOHANG) == 0);
    pid_t b = fork();
    if (b == 0) _exit(2);
    OK(waitpid(b, &st, 0) == b && WEXITSTATUS(st) == 2);
    siginfo_t si;
    OK(waitid(P_PID, a, &si, WEXITED | WNOWAIT) == 0 && si.si_pid == a && si.si_status == 1);
    OK(wait(&st) == a && WEXITSTATUS(st) == 1);
    // neto
    pid_t p = fork();
    if (p == 0) {
        pid_t n = fork();
        if (n == 0) _exit(4);
        int s;
        _exit(waitpid(n, &s, 0) == n && WEXITSTATUS(s) == 4 ? 5 : 1);
    }
    OK(WEXITSTATUS(espera(p)) == 5);
    // queda por acesso inválido aparece como SIGSEGV
    p = fork();
    if (p == 0) { *(volatile int *)8 = 1; _exit(0); }
    st = espera(p);
    OK(WIFSIGNALED(st) && WTERMSIG(st) == SIGSEGV);
}

static int clonado(void *arg) {
    volatile char buf[4096];
    buf[0] = *(char *)arg;
    return buf[0] == 'c' ? 6 : 1;
}

static void trocas(const char *eu) {
    static char pilha[64 << 10];
    char c = 'c';
    int p = clone(clonado, pilha + sizeof pilha, SIGCHLD, &c);
    OK(p > 0 && WEXITSTATUS(espera(p)) == 6);

    int v = vfork();
    if (v == 0) {
        execl(eu, "processos", "eco", "um", "dois dois", (char *)0);
        _exit(127);
    }
    OK(WEXITSTATUS(espera(v)) == 42);

    OK(execl("/nao/existe", "x", (char *)0) == -1 && errno == ENOENT);
    int fd = open("/tmp_script", O_CREAT | O_TRUNC | O_WRONLY, 0644);
    OK(fd >= 0);
    dprintf(fd, "#!%s eco\n", eu);
    close(fd);
    char *args[] = {"s", "dois dois", 0};
    pid_t q;
    struct stat sc;
    OK(stat("/tmp_script", &sc) == 0 && (sc.st_mode & 0777) == 0644);
    OK(posix_spawn(&q, "/tmp_script", 0, 0, args, environ) == EACCES);
    OK(chmod("/tmp_script", 0755) == 0);
    OK(posix_spawn(&q, "/tmp_script", 0, 0, args, environ) == 0);
    OK(WEXITSTATUS(espera(q)) == 43);
    unlink("/tmp_script");

    // saída do filho pelo pipe, como um popen
    int f[2];
    OK(pipe(f) == 0);
    posix_spawn_file_actions_t a;
    posix_spawn_file_actions_init(&a);
    posix_spawn_file_actions_adddup2(&a, f[1], 1);
    posix_spawn_file_actions_addclose(&a, f[0]);
    posix_spawn_file_actions_addclose(&a, f[1]);
    char *args2[] = {"x", "diz", 0};
    OK(posix_spawn(&q, eu, &a, 0, args2, environ) == 0);
    close(f[1]);
    char b[64] = {0};
    OK(read(f[0], b, sizeof b - 1) == 6 && strcmp(b, "ola!\n\n") == 0);
    close(f[0]);
    OK(espera(q) == 0);

    // muitos exec seguidos: nada pode se acumular
    p = fork();
    if (p == 0) {
        execl(eu, "processos", "cadeia", "50", (char *)0);
        _exit(127);
    }
    OK(WEXITSTATUS(espera(p)) == 7);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "eco")) {
        // pelo execl: um, "dois dois"; pelo shebang: o caminho do script e o argumento
        if (!strcmp(argv[2], "um")) return argc == 4 && !strcmp(argv[3], "dois dois") ? 42 : 1;
        return argc == 4 && !strcmp(argv[2], "/tmp_script") && !strcmp(argv[3], "dois dois") ? 43 : 1;
    }
    if (argc > 1 && !strcmp(argv[1], "diz")) {
        fputs("ola!\n\n", stdout);
        return 0;
    }
    if (argc > 2 && !strcmp(argv[1], "cadeia")) {
        int n = atoi(argv[2]);
        char *g = malloc(8 << 20);
        memset(g, n, 8 << 20);
        if (n == 0) return 7;
        char s[16];
        snprintf(s, sizeof s, "%d", n - 1);
        execl("/proc/self/exe", "processos", "cadeia", s, (char *)0);
        printf("cadeia %d errno=%d\n", n, errno);
        return 1;
    }
    char eu[512];
    snprintf(eu, sizeof eu, "%s", argv[0][0] == '/' ? argv[0] : "/processos");
    memoria();
    canos();
    esperas();
    trocas(eu);
    printf(falhas ? "processos: %d falhas\n" : "processos: tudo certo\n", falhas);
    return falhas != 0;
}
