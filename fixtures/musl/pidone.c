// The first process of a PID namespace (pid_namespaces(7)): what its own namespace cannot do to
// it. `pidone` checks it; `pidone segv` and `pidone abort` end as the init of Linux would.
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define OK(x)                                                                                      \
    do {                                                                                           \
        if (!(x)) {                                                                                \
            printf("line %d: %s (errno %d)\n", __LINE__, #x, errno);                               \
            exit(1);                                                                               \
        }                                                                                          \
    } while (0)

static volatile sig_atomic_t got;

static void note(int s) { got = s; }

static void nap(int ms) {
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    while (nanosleep(&t, &t) != 0 && errno == EINTR) {
    }
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "segv")) {
        signal(SIGSEGV, SIG_IGN);
        *(volatile int *)0 = 1;
        puts("ran on");
        return 0;
    }
    if (argc > 1 && !strcmp(argv[1], "abort")) abort();

    OK(getpid() == 1);
    // Its own signals: nothing happens without a handler, not even SIGKILL and SIGSTOP.
    int fatal[] = {SIGHUP, SIGINT, SIGQUIT, SIGABRT, SIGKILL, SIGSEGV, SIGPIPE,
                   SIGALRM, SIGTERM, SIGSTOP, SIGTSTP, SIGUSR1, 40};
    for (unsigned i = 0; i < sizeof fatal / sizeof *fatal; i++) {
        OK(raise(fatal[i]) == 0);
        OK(kill(1, fatal[i]) == 0);
        OK(kill(0, 0) == 0);
    }
    union sigval v = {.sival_int = 1};
    OK(sigqueue(1, SIGKILL, v) == 0);
    OK(syscall(SYS_tkill, 1, SIGKILL) == 0);
    OK(syscall(SYS_tgkill, 1, 1, SIGSTOP) == 0);

    // Nobody else: -1 reaches neither the init nor the caller.
    OK(kill(-1, SIGKILL) == -1 && errno == ESRCH);

    // A broken pipe only gives the error, and an alarm passes.
    int p[2];
    OK(pipe(p) == 0 && close(p[0]) == 0);
    OK(write(p[1], "x", 1) == -1 && errno == EPIPE);
    close(p[1]);
    alarm(1);
    nap(1200);

    // Blocked, a signal stays pending and can be waited for.
    sigset_t one;
    sigemptyset(&one);
    sigaddset(&one, SIGTERM);
    OK(sigprocmask(SIG_BLOCK, &one, 0) == 0 && kill(1, SIGTERM) == 0);
    struct timespec wait = {2, 0};
    OK(sigtimedwait(&one, 0, &wait) == SIGTERM);
    // Unblocked while pending, with no handler: dropped.
    OK(raise(SIGTERM) == 0 && sigprocmask(SIG_UNBLOCK, &one, 0) == 0);

    // With a handler it arrives.
    signal(SIGUSR2, note);
    OK(raise(SIGUSR2) == 0 && got == SIGUSR2);
    got = 0;

    // From a child, and from a child's kill of everything.
    int sleeper = fork();
    OK(sleeper >= 0);
    if (sleeper == 0) {
        for (;;) pause();
    }
    int other = fork();
    OK(other >= 0);
    if (other == 0) {
        OK(kill(1, SIGKILL) == 0 && kill(1, SIGSTOP) == 0 && kill(1, SIGTERM) == 0);
        OK(sigqueue(1, SIGKILL, v) == 0);
        OK(syscall(SYS_tgkill, 1, 1, SIGKILL) == 0);
        OK(kill(-1, SIGKILL) == 0);
        OK(kill(1, SIGUSR2) == 0);
        _exit(3);
    }
    int status;
    pid_t r;
    do r = waitpid(other, &status, 0);
    while (r == -1 && errno == EINTR);
    OK(r == other && WIFEXITED(status) && WEXITSTATUS(status) == 3);
    OK(waitpid(sleeper, &status, 0) == sleeper && WIFSIGNALED(status) && WTERMSIG(status) == SIGKILL);
    for (int i = 0; i < 200 && got != SIGUSR2; i++) nap(10);
    OK(got == SIGUSR2);

    // A child is an ordinary process.
    int f = fork();
    OK(f >= 0);
    if (f == 0) {
        raise(SIGTERM);
        _exit(9);
    }
    OK(waitpid(f, &status, 0) == f && WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);

    puts("pid1: all good");
    return 0;
}
