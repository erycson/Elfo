// ptrace: the stops of a traced thread and what the wait of its tracer says of them.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef PTRACE_EVENT_STOP
#define PTRACE_EVENT_STOP 128
#endif
#define WALL __WALL

static volatile int *shared;

static long trace(long request, pid_t pid, long addr, long data) {
    long r = syscall(SYS_ptrace, request, pid, addr, data);
    return r < 0 ? -errno : r;
}

static void nap(int ms) {
    struct timespec t = {ms / 1000, ms % 1000 * 1000000L};
    while (nanosleep(&t, &t) && errno == EINTR) {
    }
}

// The next thing that happens to `pid`, as text: "stop 19", "event 5 128", "exit 3", "killed 9".
static const char *next(pid_t pid, int options) {
    static char text[64];
    int status = 0;
    pid_t r;
    do
        r = waitpid(pid, &status, options);
    while (r < 0 && errno == EINTR);
    if (r == 0)
        return "nothing";
    if (r < 0)
        snprintf(text, sizeof text, "error %d", errno);
    else if (pid > 0 && r != pid)
        snprintf(text, sizeof text, "another");
    else if (WIFSTOPPED(status) && status >> 16)
        snprintf(text, sizeof text, "event %d %d", WSTOPSIG(status), status >> 16);
    else if (WIFSTOPPED(status))
        snprintf(text, sizeof text, "stop %d", WSTOPSIG(status));
    else if (WIFEXITED(status))
        snprintf(text, sizeof text, "exit %d", WEXITSTATUS(status));
    else if (WIFSIGNALED(status))
        snprintf(text, sizeof text, "killed %d", WTERMSIG(status));
    else
        snprintf(text, sizeof text, "status %x", status);
    return text;
}

static void field(pid_t pid, const char *name, char *to, size_t size) {
    char path[64], line[256];
    snprintf(path, sizeof path, "/proc/%d/status", pid);
    *to = 0;
    FILE *f = fopen(path, "r");
    if (!f)
        return;
    while (fgets(line, sizeof line, f))
        if (!strncmp(line, name, strlen(name))) {
            line[strcspn(line, "\n")] = 0;
            snprintf(to, size, "%s", line + strlen(name) + 2);
        }
    fclose(f);
}

static void handler(int s) { shared[s]++; }

static void counts(void) {
    for (;;) {
        shared[0]++;
        for (volatile int i = 0; i < 1000; i++) {
        }
    }
}

static int moves(void) {
    int before = shared[0];
    for (int i = 0; i < 2000 && shared[0] == before; i++)
        nap(1);
    return shared[0] != before;
}

static void me_first(void) {
    pid_t p = fork();
    if (!p) {
        signal(SIGUSR1, handler);
        signal(SIGUSR2, handler);
        long a = trace(PTRACE_TRACEME, 0, 0, 0), b = trace(PTRACE_TRACEME, 0, 0, 0);
        printf("me %ld again %ld\n", a, b);
        fflush(stdout);
        raise(SIGUSR1);
        raise(SIGUSR2);
        raise(SIGCHLD);
        _exit(40 + shared[SIGUSR1] * 2 + shared[SIGUSR2] + shared[SIGHUP]);
    }
    printf("first %s\n", next(p, 0));
    siginfo_t si;
    memset(&si, 0, sizeof si);
    long r = trace(PTRACE_GETSIGINFO, p, 0, (long)&si);
    printf("info %ld signal %d code %d own %d\n", r, si.si_signo, si.si_code, si.si_pid == p);
    char state[64], tracer[64];
    field(p, "State", state, sizeof state);
    field(p, "TracerPid", tracer, sizeof tracer);
    printf("state %s tracer %d again %s\n", state, atoi(tracer) == getpid(), next(p, WNOHANG));
    printf("not a request %ld seize %ld bad signal %ld\n", trace(99, p, 0, 0),
           trace(PTRACE_SEIZE, p, 0, 0), trace(PTRACE_CONT, p, 0, 65));
    // The first signal is dropped, the second delivered, the third ignored by default.
    printf("cont %ld %s\n", trace(PTRACE_CONT, p, 0, 0), next(p, WALL));
    printf("running %ld\n", trace(PTRACE_CONT, p, 0, SIGUSR2));
    printf("then %s", next(p, 0));
    printf(" twice %ld %ld", trace(PTRACE_CONT, p, 0, SIGCHLD), trace(PTRACE_CONT, p, 0, 0));
    printf(" %s\n", next(p, 0));
    shared[SIGUSR1] = shared[SIGUSR2] = 0;
}

static void of_exec(char *self) {
    pid_t p = fork();
    if (!p) {
        trace(PTRACE_TRACEME, 0, 0, 0);
        execl(self, self, "seven", (char *)0);
        _exit(1);
    }
    printf("exec %s", next(p, 0));
    siginfo_t si;
    memset(&si, 0, sizeof si);
    trace(PTRACE_GETSIGINFO, p, 0, (long)&si);
    printf(" code %d own %d", si.si_code, si.si_pid == p);
    trace(PTRACE_CONT, p, 0, 0);
    printf(" %s\n", next(p, 0));
}

static void attach(int other) {
    // `other`: the traced one is the child of a child, that the tracer does not wait for otherwise.
    int out[2];
    pipe(out);
    shared[0] = 0;
    pid_t child = fork();
    if (!child) {
        pid_t p = other ? fork() : 0;
        if (other && p) {
            write(out[1], &p, sizeof p);
            siginfo_t si;
            memset(&si, 0, sizeof si);
            waitid(P_PID, p, &si, WEXITED);
            shared[1] = si.si_code * 100 + si.si_status;
            _exit(0);
        }
        signal(SIGUSR1, handler);
        counts();
    }
    pid_t p = child;
    if (other)
        read(out[0], &p, sizeof p);
    moves();
    printf("attach %ld again %ld", trace(PTRACE_ATTACH, p, 0, 0), trace(PTRACE_ATTACH, p, 0, 0));
    printf(" %s moves %d", next(p, 0), moves() && moves());
    printf(" cont %ld moves %d\n", trace(PTRACE_CONT, p, 0, 0), moves());
    kill(p, SIGUSR1);
    printf("signal %s", next(p, 0));
    printf(" as another %ld", trace(PTRACE_CONT, p, 0, SIGUSR1));
    printf(" moves %d got %d\n", moves(), shared[SIGUSR1]);
    kill(p, SIGSTOP);
    printf("stopping %s", next(p, 0));
    trace(PTRACE_CONT, p, 0, SIGSTOP);
    printf(" group %s", next(p, 0));
    siginfo_t si;
    printf(" info %ld", trace(PTRACE_GETSIGINFO, p, 0, (long)&si));
    trace(PTRACE_CONT, p, 0, 0);
    printf(" moves %d\n", moves());
    kill(p, SIGCONT);
    printf("going on %s", next(p, 0));
    trace(PTRACE_CONT, p, 0, SIGCONT);
    kill(p, SIGUSR1);
    printf(" %s detach %ld", next(p, 0), trace(PTRACE_DETACH, p, 0, 0));
    printf(" moves %d got %d cont %ld\n", moves(), shared[SIGUSR1], trace(PTRACE_CONT, p, 0, 0));
    printf("attach %ld", trace(PTRACE_ATTACH, p, 0, 0));
    printf(" %s", next(p, 0));
    kill(p, SIGKILL);
    printf(" %s", next(p, 0));
    if (other) {
        printf(" parent %s", next(child, 0));
        printf(" saw %d", shared[1]);
    }
    printf(" %s\n", next(p, 0));
    shared[SIGUSR1] = 0;
    close(out[0]);
    close(out[1]);
}

static void seize(void) {
    shared[0] = 0;
    pid_t p = fork();
    if (!p)
        counts();
    moves();
    printf("seize %ld bad %ld", trace(PTRACE_SEIZE, p, 0, 0), trace(PTRACE_SEIZE, p, 1, 0));
    printf(" moves %d %s stopped %ld\n", moves(), next(p, WNOHANG), trace(PTRACE_CONT, p, 0, 0));
    printf("interrupt %ld %s", trace(PTRACE_INTERRUPT, p, 0, 0), next(p, 0));
    siginfo_t si;
    long r = trace(PTRACE_GETSIGINFO, p, 0, (long)&si);
    printf(" info %ld %d %x", r, si.si_signo, si.si_code);
    printf(" cont %ld moves %d\n", trace(PTRACE_CONT, p, 0, 0), moves());
    kill(p, SIGTSTP);
    printf("stopping %s", next(p, 0));
    printf(" listen %ld", trace(PTRACE_LISTEN, p, 0, 0));
    trace(PTRACE_CONT, p, 0, SIGTSTP);
    printf(" group %s", next(p, 0));
    printf(" listen %ld %s", trace(PTRACE_LISTEN, p, 0, 0), next(p, WNOHANG));
    nap(30);
    int before = shared[0];
    nap(30);
    printf(" still %d", before == shared[0]);
    kill(p, SIGCONT);
    printf(" %s", next(p, 0));
    trace(PTRACE_CONT, p, 0, 0);
    printf(" %s", next(p, 0));
    trace(PTRACE_CONT, p, 0, 0);
    printf(" moves %d\n", moves());
    trace(PTRACE_INTERRUPT, p, 0, 0);
    printf("kill %s %ld", next(p, 0), trace(PTRACE_KILL, p, 0, 0));
    printf(" %s\n", next(p, 0));
}

static volatile int go;
static void *idle(void *tid) {
    *(volatile int *)tid = gettid();
    while (!go)
        nap(5);
    return 0;
}

// Each thread stops by itself.
static void threads(void) {
    shared[0] = shared[1] = shared[2] = shared[3] = 0;
    pid_t p = fork();
    if (!p) {
        pthread_t t[2];
        pthread_create(&t[0], 0, idle, (void *)&shared[1]);
        pthread_create(&t[1], 0, idle, (void *)&shared[2]);
        while (!shared[3])
            shared[0]++;
        go = 1;
        pthread_join(t[0], 0);
        pthread_join(t[1], 0);
        _exit(6);
    }
    while (!shared[1] || !shared[2])
        nap(1);
    int one = shared[1], two = shared[2];
    printf("thread %ld %s", trace(PTRACE_SEIZE, one, 0, 0), next(one, WALL | WNOHANG));
    trace(PTRACE_INTERRUPT, one, 0, 0);
    printf(" %s others move %d", next(-1, WALL), moves());
    printf(" second %ld", trace(PTRACE_ATTACH, two, 0, 0));
    printf(" %s", next(two, WALL));
    printf(" cont %ld %ld\n", trace(PTRACE_CONT, one, 0, 0), trace(PTRACE_CONT, two, 0, 0));
    shared[3] = 1;
    printf("ends %s", next(one, WALL));
    printf(" %s", next(two, WALL));
    printf(" %s\n", next(p, 0));
}

// The tracer goes: what it traced goes on, or dies with it if it said so.
static void gone(int kills) {
    shared[0] = 0;
    pid_t p = fork();
    if (!p) {
        // The tracer is not one of those it descends from.
        prctl(PR_SET_PTRACER, PR_SET_PTRACER_ANY);
        counts();
    }
    moves();
    pid_t tracer = fork();
    if (!tracer) {
        long r = trace(PTRACE_SEIZE, p, 0, kills ? PTRACE_O_EXITKILL : 0);
        trace(PTRACE_INTERRUPT, p, 0, 0);
        shared[1] = r == 0 && !strcmp(next(p, 0), "event 5 128");
        raise(SIGKILL);
    }
    printf("tracer %s stopped %d", next(tracer, 0), shared[1]);
    if (!kills) {
        printf(" goes on %d", moves());
        kill(p, SIGTERM);
    }
    printf(" %s\n", next(p, 0));
}

int main(int c, char **v) {
    if (c > 1)
        return 7;
    alarm(60);
    setvbuf(stdout, 0, _IOLBF, 0);
    shared = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    printf("none %ld %ld\n", trace(PTRACE_ATTACH, 99999, 0, 0), trace(PTRACE_CONT, getppid(), 0, 0));
    me_first();
    of_exec(v[0]);
    attach(0);
    attach(1);
    seize();
    threads();
    gone(0);
    gone(1);
    return 0;
}
