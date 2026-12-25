// RLIMIT_NPROC at execve: a change of user past the limit does not fail, the next execve does.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

static char *self;

static void limit(rlim_t n) {
    struct rlimit r = {n, 4096};
    setrlimit(RLIMIT_NPROC, &r);
}

// A process of the user 1000 that waits.
static pid_t idle(void) {
    int p[2];
    char c;
    if (pipe(p))
        return -1;
    pid_t child = fork();
    if (!child) {
        if (setuid(1000))
            _exit(2);
        write(p[1], "x", 1);
        for (;;)
            pause();
    }
    read(p[0], &c, 1);
    close(p[0]);
    close(p[1]);
    return child;
}

// Becomes `uid` under the limit `n`, runs the program again under `later`; its status, or the
// errno of the execve (a second one after it, when `again`).
static int attempt(uid_t uid, rlim_t n, rlim_t later, int again) {
    pid_t c = fork();
    if (!c) {
        limit(n);
        if (setuid(uid))
            _exit(99);
        limit(later);
        execl(self, self, "ran", (char *)0);
        int e = errno;
        if (again) {
            limit(4096);
            execl(self, self, "ran", (char *)0);
        }
        _exit(e);
    }
    int s = 0;
    waitpid(c, &s, 0);
    return WEXITSTATUS(s);
}

int main(int argc, char **argv) {
    if (argc > 1)
        return 50;
    self = argv[0];
    pid_t a = idle(), b = idle();
    // Two others, so the limit is 1: past it at the setuid and at the execve.
    printf("past %d\n", attempt(1000, 1, 1, 0) == EAGAIN);
    // The setuid counts before the change: two are not more than two.
    printf("at %d\n", attempt(1000, 2, 2, 0));
    printf("raised %d\n", attempt(1000, 1, 4096, 0));
    printf("again %d\n", attempt(1000, 1, 1, 1));
    // Lowered only after the change: the flag is not set.
    printf("lowered %d\n", attempt(1000, 4096, 1, 0));
    printf("another user %d\n", attempt(1001, 1, 1, 0));
    printf("root %d\n", attempt(0, 1, 1, 0));
    kill(a, SIGKILL);
    kill(b, SIGKILL);
    while (wait(0) > 0)
        ;
    return 0;
}
