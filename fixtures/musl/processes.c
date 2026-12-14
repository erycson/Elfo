// Step 11: fork, vfork, clone, wait, pipe, execve, shebang, posix_spawn.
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
#include <sys/random.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
static int failures;
#define OK(c) do { if (!(c)) { failures++; printf("FAILED %s:%d errno=%d\n", #c, __LINE__, errno); fflush(stdout); } } while (0)

static int global = 1;
static __thread int local_tls = 7;

static int wait_for(pid_t p) {
    int st = 0;
    OK(waitpid(p, &st, 0) == p);
    return st;
}

static void memory(void) {
    int *priv = mmap(0, 1 << 16, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int *shared = mmap(0, 1 << 16, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    char *heap = malloc(100);
    int stack = 5;
    strcpy(heap, "parent");
    priv[0] = 10;
    shared[0] = 20;
    pid_t me = getpid();
    pid_t p = fork();
    OK(p >= 0);
    if (p == 0) {
        OK(getpid() != me && getppid() == me);
        OK(global == 1 && stack == 5 && local_tls == 7 && priv[0] == 10 && shared[0] == 20);
        global = 2;
        stack = 6;
        local_tls = 8;
        priv[0] = 11;
        shared[0] = 21;
        strcpy(heap, "child");
        char *n = malloc(1 << 20);
        memset(n, 1, 1 << 20);
        _exit(failures ? 99 : 3);
    }
    int st = wait_for(p);
    OK(WIFEXITED(st) && WEXITSTATUS(st) == 3);
    OK(global == 1 && stack == 5 && local_tls == 7 && priv[0] == 10 && shared[0] == 21);
    OK(strcmp(heap, "parent") == 0);
    OK(waitpid(-1, &st, 0) == -1 && errno == ECHILD);
}

// Random bytes belong to each process: a fork copies the memory, not what will be drawn next.
static void randomness(void) {
    unsigned char mine[16], child[2][16];
    OK(getrandom(mine, 16, 0) == 16);
    for (int i = 0; i < 2; i++) {
        int f[2];
        OK(pipe(f) == 0);
        pid_t p = fork();
        if (p == 0) {
            OK(getrandom(mine, 16, 0) == 16);
            _exit(write(f[1], mine, 16) == 16 ? 0 : 1);
        }
        OK(read(f[0], child[i], 16) == 16);
        OK(wait_for(p) == 0);
        close(f[0]);
        close(f[1]);
    }
    OK(memcmp(child[0], child[1], 16) != 0);
}

static void pipes(void) {
    int f[2];
    OK(pipe(f) == 0);
    struct stat s;
    OK(fstat(f[0], &s) == 0 && S_ISFIFO(s.st_mode));
    pid_t p = fork();
    if (p == 0) {
        close(f[0]);
        // more than the pipe's capacity: the parent has to keep reading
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
    OK(wait_for(p) == 0);

    // no reader: SIGPIPE kills; when ignored, returns EPIPE
    OK(pipe(f) == 0);
    close(f[0]);
    p = fork();
    if (p == 0) {
        write(f[1], "a", 1);
        _exit(0);
    }
    int st = wait_for(p);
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

static void waits(void) {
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
    // grandchild
    pid_t p = fork();
    if (p == 0) {
        pid_t n = fork();
        if (n == 0) _exit(4);
        int s;
        _exit(waitpid(n, &s, 0) == n && WEXITSTATUS(s) == 4 ? 5 : 1);
    }
    OK(WEXITSTATUS(wait_for(p)) == 5);
    // death by an invalid access shows up as SIGSEGV
    p = fork();
    if (p == 0) { *(volatile int *)8 = 1; _exit(0); }
    st = wait_for(p);
    OK(WIFSIGNALED(st) && WTERMSIG(st) == SIGSEGV);
}

static int cloned(void *arg) {
    volatile char buf[4096];
    buf[0] = *(char *)arg;
    return buf[0] == 'c' ? 6 : 1;
}

static void execs(const char *self) {
    static char stack[64 << 10];
    char c = 'c';
    int p = clone(cloned, stack + sizeof stack, SIGCHLD, &c);
    OK(p > 0 && WEXITSTATUS(wait_for(p)) == 6);

    int v = vfork();
    if (v == 0) {
        execl(self, "processes", "echo", "one", "two two", (char *)0);
        _exit(127);
    }
    OK(WEXITSTATUS(wait_for(v)) == 42);

    OK(execl("/does/not/exist", "x", (char *)0) == -1 && errno == ENOENT);
    int fd = open("/tmp_script", O_CREAT | O_TRUNC | O_WRONLY, 0644);
    OK(fd >= 0);
    dprintf(fd, "#!%s echo\n", self);
    close(fd);
    char *args[] = {"s", "two two", 0};
    pid_t q;
    struct stat sc;
    OK(stat("/tmp_script", &sc) == 0 && (sc.st_mode & 0777) == 0644);
    OK(posix_spawn(&q, "/tmp_script", 0, 0, args, environ) == EACCES);
    OK(chmod("/tmp_script", 0755) == 0);
    OK(posix_spawn(&q, "/tmp_script", 0, 0, args, environ) == 0);
    OK(WEXITSTATUS(wait_for(q)) == 43);
    unlink("/tmp_script");

    // the child's output through the pipe, like a popen
    int f[2];
    OK(pipe(f) == 0);
    posix_spawn_file_actions_t a;
    posix_spawn_file_actions_init(&a);
    posix_spawn_file_actions_adddup2(&a, f[1], 1);
    posix_spawn_file_actions_addclose(&a, f[0]);
    posix_spawn_file_actions_addclose(&a, f[1]);
    char *args2[] = {"x", "say", 0};
    OK(posix_spawn(&q, self, &a, 0, args2, environ) == 0);
    close(f[1]);
    char b[64] = {0};
    OK(read(f[0], b, sizeof b - 1) == 8 && strcmp(b, "hello!\n\n") == 0);
    close(f[0]);
    OK(wait_for(q) == 0);

    // many execs in a row: nothing can accumulate
    p = fork();
    if (p == 0) {
        execl(self, "processes", "chain", "50", (char *)0);
        _exit(127);
    }
    OK(WEXITSTATUS(wait_for(p)) == 7);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "echo")) {
        // through execl: one, "two two"; through the shebang: the script path and the argument
        if (!strcmp(argv[2], "one")) return argc == 4 && !strcmp(argv[3], "two two") ? 42 : 1;
        return argc == 4 && !strcmp(argv[2], "/tmp_script") && !strcmp(argv[3], "two two") ? 43 : 1;
    }
    if (argc > 1 && !strcmp(argv[1], "say")) {
        fputs("hello!\n\n", stdout);
        return 0;
    }
    if (argc > 2 && !strcmp(argv[1], "chain")) {
        int n = atoi(argv[2]);
        char *g = malloc(8 << 20);
        memset(g, n, 8 << 20);
        if (n == 0) return 7;
        char s[16];
        snprintf(s, sizeof s, "%d", n - 1);
        execl("/proc/self/exe", "processes", "chain", s, (char *)0);
        printf("chain %d errno=%d\n", n, errno);
        return 1;
    }
    char self[512];
    snprintf(self, sizeof self, "%s", argv[0][0] == '/' ? argv[0] : "/processes");
    memory();
    randomness();
    pipes();
    waits();
    execs(self);
    printf(failures ? "processes: %d failures\n" : "processes: all good\n", failures);
    return failures != 0;
}
