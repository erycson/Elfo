// ptrace: a wait that the tracer cuts goes on until when it was to end; one that a handler cuts ends.
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/select.h>
#include <sys/syscall.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define LONG 400

static volatile int *shared;

static long trace(long request, pid_t pid, long addr, long data) {
    long r = syscall(SYS_ptrace, request, pid, addr, data);
    return r < 0 ? -errno : r;
}

static long now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static long waits(int which) {
    struct timespec t = {0, LONG * 1000000L};
    struct timeval v = {0, LONG * 1000};
    int word = 0;
    sigset_t none;
    struct epoll_event e;
    sigemptyset(&none);
    struct { void *set; long size; } six = {&none, 8};
    switch (which) {
    case 0: return syscall(SYS_nanosleep, &t, 0);
    case 1: return syscall(SYS_poll, 0, 0, LONG);
    case 2: return syscall(SYS_futex, &word, 128, 0, &t, 0, 0);
    case 3: return syscall(SYS_select, 0, 0, 0, 0, &v);
    case 4: return syscall(SYS_ppoll, 0, 0, &t, &none, 8);
    case 5: return syscall(SYS_pselect6, 0, 0, 0, 0, &t, &six);
    case 6: return syscall(SYS_epoll_wait, epoll_create1(0), &e, 1, LONG);
    }
    return 0;
}

static void handler(int s) { (void)s; }

static const char *stop(pid_t pid) {
    static char b[40];
    int st = 0;
    waitpid(pid, &st, __WALL);
    snprintf(b, sizeof b, WIFSTOPPED(st) ? "stop %d" : "end %x", WIFSTOPPED(st) ? WSTOPSIG(st) : st);
    return b;
}

static struct user_regs_struct regs(pid_t pid) {
    struct user_regs_struct r;
    trace(PTRACE_GETREGS, pid, 0, (long)&r);
    return r;
}

int main(void) {
    static const char *names[] = {"nanosleep", "poll", "futex", "select", "ppoll", "pselect", "epoll"};
    shared = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    signal(SIGUSR1, handler);
    for (int i = 0; i < 7; i++) {
        for (int with = 0; with < 2; with++) {
            *shared = 0;
            fflush(stdout);
            pid_t pid = fork();
            if (!pid) {
                *shared = 1;
                long since = now(), r = waits(i);
                int e = r < 0 ? errno : 0;
                long took = now() - since;
                shared[1] = e;
                shared[2] = took < LONG - 20 ? -1 : took > 3 * LONG ? 1 : 0;
                _exit(0);
            }
            while (!*shared)
                usleep(1000);
            usleep(60000);
            printf("%s", names[i]);
            trace(PTRACE_SEIZE, pid, 0, 0);
            trace(PTRACE_INTERRUPT, pid, 0, 0);
            printf(" %s", stop(pid));
            struct user_regs_struct r = regs(pid);
            printf(" of %lld with %lld", (long long)r.orig_rax, (long long)r.rax);
            trace(PTRACE_CONT, pid, 0, 0);
            usleep(60000);
            // Dropped, or with its handler.
            kill(pid, SIGUSR1);
            printf(" %s", stop(pid));
            if (i != 6)
                printf(" of %lld with %lld", (long long)regs(pid).orig_rax, (long long)regs(pid).rax);
            trace(PTRACE_CONT, pid, 0, with ? SIGUSR1 : 0);
            printf(" %s errno %d time %d\n", stop(pid), shared[1], shared[2]);
        }
    }
    // One that only a handler ends.
    pid_t pid = fork();
    if (!pid) {
        pause();
        _exit(errno);
    }
    usleep(60000);
    trace(PTRACE_ATTACH, pid, 0, 0);
    printf("pause %s", stop(pid));
    trace(PTRACE_CONT, pid, 0, 0);
    usleep(60000);
    kill(pid, SIGUSR1);
    printf(" %s", stop(pid));
    trace(PTRACE_DETACH, pid, 0, SIGUSR1);
    int st;
    waitpid(pid, &st, 0);
    printf(" ends %d\n", WEXITSTATUS(st));
    return 0;
}
