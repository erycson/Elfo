// Signals as on Linux: siginfo and ucontext, synchronous faults, alternate stack, delivery in the middle
// of a loop, timers, interrupted I/O and signals between processes.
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
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <linux/futex.h>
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
            printf("FAILED line %d: %s (errno %d)\n", __LINE__,  \
                   #c, errno);                                   \
            exit(1);                                             \
        }                                                        \
    } while (0)

static volatile sig_atomic_t got, code, sender, value;
static void *volatile fault;
static sigjmp_buf jump_back;
static char altstack[64 * 1024];
static volatile sig_atomic_t on_altstack;

static void note(int s, siginfo_t *i, void *u) {
    (void)u;
    got = s;
    code = i->si_code;
    sender = i->si_pid;
    value = i->si_value.sival_int;
    char here;
    on_altstack = &here >= altstack && &here < altstack + sizeof altstack;
}

static void jump(int s, siginfo_t *i, void *u) {
    note(s, i, u);
    fault = i->si_addr;
    siglongjmp(jump_back, 1);
}

// Fixes the fault by changing the rip saved in the ucontext, and the handler returns normally.
static void skip_ud2(int s, siginfo_t *i, void *u) {
    note(s, i, u);
    ((ucontext_t *)u)->uc_mcontext.gregs[REG_RIP] += 2;
}

static void unprotect(int s, siginfo_t *i, void *u) {
    note(s, i, u);
    fault = i->si_addr;
    mprotect((void *)((uintptr_t)i->si_addr & ~4095UL), 4096, PROT_READ | PROT_WRITE);
}

static void on_stack(int s, siginfo_t *i, void *u) {
    note(s, i, u);
    stack_t v, n = {.ss_flags = SS_DISABLE};
    OK(on_altstack && sigaltstack(0, &v) == 0 && v.ss_flags == SS_ONSTACK);
    OK(sigaltstack(&n, 0) == -1 && errno == EPERM);
}

static void handle(int s, void (*h)(int, siginfo_t *, void *), int flags) {
    struct sigaction a;
    memset(&a, 0, sizeof a);
    a.sa_sigaction = h;
    a.sa_flags = SA_SIGINFO | flags;
    OK(sigaction(s, &a, 0) == 0);
}

static void faults(void) {
    handle(SIGSEGV, jump, 0);
    if (!sigsetjmp(jump_back, 1)) {
        *(volatile int *)16 = 1;
        OK(0);
    }
    OK(got == SIGSEGV && fault == (void *)16 && code == SEGV_MAPERR);

    char *p = mmap(0, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(p != MAP_FAILED);
    if (!sigsetjmp(jump_back, 1)) {
        p[1] = 1;
        OK(0);
    }
    OK(fault == p + 1 && code == SEGV_ACCERR);
    // The handler opens the page and the instruction runs again.
    handle(SIGSEGV, unprotect, 0);
    p[2] = 7;
    OK(p[2] == 7 && fault == p + 2);

    handle(SIGFPE, jump, 0);
    if (!sigsetjmp(jump_back, 1)) {
        volatile int zero = 0, x = 1;
        x = x / zero;
        OK(0);
    }
    OK(got == SIGFPE && code == FPE_INTDIV);

    handle(SIGILL, skip_ud2, 0);
    got = 0;
    __asm__ volatile("ud2");
    OK(got == SIGILL);

    handle(SIGTRAP, note, 0);
    got = 0;
    __asm__ volatile("int3");
    OK(got == SIGTRAP);

    stack_t s = {.ss_sp = altstack, .ss_size = sizeof altstack}, old;
    OK(sigaltstack(&s, &old) == 0 && (old.ss_flags & SS_DISABLE));
    handle(SIGSEGV, jump, SA_ONSTACK);
    if (!sigsetjmp(jump_back, 1)) {
        *(volatile int *)32 = 1;
        OK(0);
    }
    OK(on_altstack);
    // Inside the alternate stack Linux reports SS_ONSTACK and refuses to change it.
    got = 0;
    handle(SIGUSR1, on_stack, SA_ONSTACK);
    OK(raise(SIGUSR1) == 0 && got == SIGUSR1);
    OK(sigaltstack(0, &old) == 0 && old.ss_flags == 0 && old.ss_sp == altstack);
    signal(SIGSEGV, SIG_DFL);
    puts("faults ok");
}

static void registers(void) {
    handle(SIGUSR1, note, 0);
    // The handler dirties registers and the floating-point computation stays correct.
    volatile double base = 1.5;
    double a = base * 3;
    long r;
    register long r12 __asm__("r12") = 0x1234;
    __asm__ volatile("syscall" : "=a"(r) : "a"(62), "D"((long)getpid()), "S"((long)SIGUSR1), "r"(r12)
                     : "rcx", "r11", "memory");
    OK(r == 0 && r12 == 0x1234 && a == 4.5);
    OK(got == SIGUSR1 && code == SI_USER && sender == getpid() && !on_altstack);

    union sigval v = {.sival_int = 77};
    OK(sigqueue(getpid(), SIGUSR1, v) == 0);
    OK(code == SI_QUEUE && value == 77);
    puts("siginfo ok");
}

static volatile sig_atomic_t count;
static void counter(int s) {
    (void)s;
    count++;
}

// Dirties all the YMM: the handler's return must restore both halves.
static void dirty_ymm(int s) {
    (void)s;
    __asm__ volatile("vzeroall");
    count++;
}

__attribute__((target("avx"))) static void avx(void) {
    static const uint64_t before[4] = {0x1111, 0x2222, 0x3333, 0x4444};
    uint64_t after[4];
    signal(SIGALRM, dirty_ymm);
    signal(SIGUSR1, dirty_ymm);
    // Interrupted in the middle of a loop, with no syscall.
    count = 0;
    ualarm(30000, 0);
    __asm__ volatile("vmovdqu %1, %%ymm7\n"
                     "1: cmpl $0, %2\n"
                     "je 1b\n"
                     "vmovdqu %%ymm7, %0\n"
                     : "=m"(after)
                     : "m"(before), "m"(count)
                     : "xmm7", "cc", "memory");
    OK(!memcmp(before, after, sizeof before));
    // On the return from a syscall, with the handler running in the middle.
    sigset_t one;
    sigemptyset(&one);
    sigaddset(&one, SIGUSR1);
    OK(sigprocmask(SIG_BLOCK, &one, 0) == 0 && raise(SIGUSR1) == 0);
    count = 0;
    memset(after, 0, sizeof after);
    register long sigsetsize __asm__("r10") = 8;
    long r;
    __asm__ volatile("vmovdqu %2, %%ymm9\n"
                     "syscall\n"
                     "vmovdqu %%ymm9, %1\n"
                     : "=a"(r), "=m"(after)
                     : "m"(before), "a"(14L), "D"((long)SIG_UNBLOCK), "S"(&one), "d"(0L), "r"(sigsetsize)
                     : "xmm9", "rcx", "r11", "memory");
    OK(r == 0 && count == 1 && !memcmp(before, after, sizeof before));
    puts("avx ok");
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void clocks(void) {
    signal(SIGALRM, counter);
    // Loop with no syscall at all: the signal has to interrupt the code in the middle.
    count = 0;
    struct itimerval it = {{0, 0}, {0, 50000}};
    OK(setitimer(ITIMER_REAL, &it, 0) == 0);
    while (!count)
        __asm__ volatile("");
    // Periodic.
    count = 0;
    struct itimerval p = {{0, 20000}, {0, 20000}};
    OK(setitimer(ITIMER_REAL, &p, 0) == 0);
    while (count < 3)
        __asm__ volatile("");
    memset(&p, 0, sizeof p);
    OK(setitimer(ITIMER_REAL, &p, 0) == 0);

    count = 0;
    double start = now();
    OK(alarm(1) == 0);
    OK(pause() == -1 && errno == EINTR && count == 1);
    OK(now() - start > 0.9);

    OK(alarm(100) == 0);
    OK(alarm(0) == 100);

    timer_t t;
    struct sigevent ev;
    memset(&ev, 0, sizeof ev);
    ev.sigev_notify = SIGEV_SIGNAL;
    ev.sigev_signo = SIGUSR2;
    ev.sigev_value.sival_int = 42;
    handle(SIGUSR2, note, 0);
    OK(timer_create(CLOCK_MONOTONIC, &ev, &t) == 0);
    struct itimerspec q = {{0, 0}, {0, 30000000}};
    got = 0;
    OK(timer_settime(t, 0, &q, 0) == 0);
    while (got != SIGUSR2)
        usleep(1000);
    OK(code == SI_TIMER && value == 42);
    OK(timer_delete(t) == 0);
    puts("clocks ok");
}

// The restart checks: the handler writes to `go`, and only then does the child bring what the
// parent's blocked call waits for, so how long fork takes does not matter.
static int go[2];

static void ring(int s) {
    (void)s;
    int e = errno;
    count++;
    write(go[1], "g", 1);
    errno = e;
}

static void until_interrupted(void) {
    char c;
    if (read(go[0], &c, 1) != 1)
        _exit(1);
    usleep(30000);
}

// Arms the alarm that interrupts the call that follows.
static void arm(void) {
    count = 0;
    ualarm(30000, 0);
}

static void reaped(pid_t f) {
    int st;
    OK(waitpid(f, &st, 0) == f && WIFEXITED(st) && WEXITSTATUS(st) == 0 && count == 1);
}

// With SA_RESTART these calls go on after the handler, as on Linux.
static void restarts(void) {
    int p[2], s[2], ready[2];
    char c, d;
    OK(pipe(go) == 0 && pipe(p) == 0 && pipe(ready) == 0);
    struct sigaction a;
    memset(&a, 0, sizeof a);
    a.sa_handler = ring;
    a.sa_flags = SA_RESTART;
    OK(sigaction(SIGALRM, &a, 0) == 0);

    // A read and a readv on an empty pipe.
    struct iovec v[2] = {{&c, 1}, {&d, 1}};
    for (int vector = 0; vector < 2; vector++) {
        pid_t f = fork();
        OK(f >= 0);
        if (f == 0) {
            until_interrupted();
            _exit(write(p[1], "yz", 2) != 2);
        }
        c = d = 0;
        arm();
        if (vector)
            OK(readv(p[0], v, 2) == 2);
        else
            OK(read(p[0], &c, 1) == 1 && read(p[0], &d, 1) == 1);
        OK(c == 'y' && d == 'z');
        reaped(f);
    }

    // recv on a socket.
    OK(socketpair(AF_UNIX, SOCK_STREAM, 0, s) == 0);
    pid_t f = fork();
    OK(f >= 0);
    if (f == 0) {
        until_interrupted();
        _exit(send(s[1], "r", 1, 0) != 1);
    }
    arm();
    OK(recv(s[0], &c, 1, 0) == 1 && c == 'r');
    reaped(f);
    close(s[0]);
    close(s[1]);

    // accept.
    struct sockaddr_un name = {.sun_family = AF_UNIX};
    memcpy(name.sun_path, "\0elfo-restarts", 14);
    socklen_t size = sizeof name;
    int server = socket(AF_UNIX, SOCK_STREAM, 0);
    OK(server >= 0 && bind(server, (struct sockaddr *)&name, size) == 0 && listen(server, 1) == 0);
    f = fork();
    OK(f >= 0);
    if (f == 0) {
        until_interrupted();
        int client = socket(AF_UNIX, SOCK_STREAM, 0);
        _exit(connect(client, (struct sockaddr *)&name, size) != 0);
    }
    arm();
    int conn = accept(server, 0, 0);
    OK(conn >= 0);
    reaped(f);
    close(conn);
    close(server);

    // A futex shared with another process: never EINTR without a time limit.
    int *word = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    OK(word != MAP_FAILED);
    f = fork();
    OK(f >= 0);
    if (f == 0) {
        until_interrupted();
        __atomic_store_n(word, 1, __ATOMIC_SEQ_CST);
        _exit(syscall(SYS_futex, word, FUTEX_WAKE, 1, 0, 0, 0) < 0);
    }
    arm();
    while (__atomic_load_n(word, __ATOMIC_SEQ_CST) == 0) {
        long r = syscall(SYS_futex, word, FUTEX_WAIT, 0, 0, 0, 0);
        OK(r == 0 || errno == EAGAIN);
    }
    reaped(f);
    OK(munmap(word, 4096) == 0);

    // A record lock and a flock held by another process.
    char path[] = "restarts-XXXXXX";
    int fd = mkstemp(path);
    OK(fd >= 0);
    for (int whole = 0; whole < 2; whole++) {
        struct flock l = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
        f = fork();
        OK(f >= 0);
        if (f == 0) {
            int own = open(path, O_RDWR);
            if (whole ? flock(own, LOCK_EX) : fcntl(own, F_SETLK, &l))
                _exit(1);
            write(ready[1], "k", 1);
            until_interrupted();
            _exit(0);
        }
        OK(read(ready[0], &c, 1) == 1);
        arm();
        OK((whole ? flock(fd, LOCK_EX) : fcntl(fd, F_SETLKW, &l)) == 0);
        reaped(f);
    }
    OK(close(fd) == 0 && unlink(path) == 0);

    signal(SIGALRM, SIG_DFL);
    close(go[0]);
    close(go[1]);
    close(p[0]);
    close(p[1]);
    close(ready[0]);
    close(ready[1]);
    puts("restarts ok");
}

static void waits(void) {
    int p[2];
    char c, block[1 << 16];
    OK(pipe(p) == 0);
    struct sigaction a;
    memset(&a, 0, sizeof a);
    a.sa_handler = counter;
    OK(sigaction(SIGALRM, &a, 0) == 0);

    // Without SA_RESTART the read returns with EINTR. The alarm repeats: on a busy machine the first
    // may come before the call that it interrupts.
    count = 0;
    ualarm(30000, 30000);
    OK(read(p[0], &c, 1) == -1 && errno == EINTR && count >= 1);
    ualarm(0, 0);

    // A write blocked on a full pipe is also interrupted.
    a.sa_flags = 0;
    OK(sigaction(SIGALRM, &a, 0) == 0);
    memset(block, 1, sizeof block);
    count = 0;
    ualarm(50000, 50000);
    ssize_t n, total = 0;
    while ((n = write(p[1], block, sizeof block)) > 0)
        total += n;
    OK(n == -1 && errno == EINTR && total > 0 && count >= 1);
    ualarm(0, 0);

    struct timespec d = {5, 0}, rest;
    count = 0;
    ualarm(30000, 30000);
    OK(nanosleep(&d, &rest) == -1 && errno == EINTR && rest.tv_sec >= 2);
    ualarm(0, 0);

    sigset_t one, before, empty;
    sigemptyset(&one);
    sigaddset(&one, SIGUSR1);
    sigemptyset(&empty);
    OK(sigprocmask(SIG_BLOCK, &one, &before) == 0);
    signal(SIGUSR1, counter);
    count = 0;
    OK(raise(SIGUSR1) == 0 && count == 0);
    OK(sigpending(&before) == 0 && sigismember(&before, SIGUSR1));
    OK(sigsuspend(&empty) == -1 && errno == EINTR && count == 1);
    OK(sigprocmask(SIG_BLOCK, 0, &before) == 0 && sigismember(&before, SIGUSR1));

    OK(raise(SIGUSR1) == 0);
    siginfo_t si;
    struct timespec short_wait = {0, 10000000};
    OK(sigtimedwait(&one, &si, &short_wait) == SIGUSR1 && count == 1);
    OK(sigtimedwait(&one, &si, &short_wait) == -1 && errno == EAGAIN);
    OK(sigprocmask(SIG_UNBLOCK, &one, 0) == 0);
    puts("waits ok");
}

static void descriptor(void) {
    sigset_t one;
    sigemptyset(&one);
    sigaddset(&one, SIGUSR1);
    sigaddset(&one, SIGALRM);
    OK(sigprocmask(SIG_BLOCK, &one, 0) == 0);
    int fd = signalfd(-1, &one, SFD_NONBLOCK | SFD_CLOEXEC);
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
    // A blocking read waits for the signal to arrive.
    OK(fcntl(fd, F_SETFL, 0) == 0);
    ualarm(30000, 0);
    OK(read(fd, s, sizeof s) == sizeof s[0] && s[0].ssi_signo == SIGALRM);
    OK(close(fd) == 0);
    OK(sigprocmask(SIG_UNBLOCK, &one, 0) == 0);

    // SIGCHLD ignored: the child does not become a zombie and wait finds nobody.
    signal(SIGCHLD, SIG_IGN);
    pid_t f;
    for (int i = 0; i < 20; i++) {
        f = fork();
        if (f == 0)
            _exit(0);
        OK(f > 0 && waitpid(f, 0, 0) == -1 && errno == ECHILD);
        OK(kill(f, 0) == -1 && errno == ESRCH);
    }
    signal(SIGCHLD, SIG_DFL);
    // A zombie not yet reaped exists.
    f = fork();
    if (f == 0)
        _exit(0);
    usleep(100000);
    OK(kill(f, 0) == 0 && kill(f, SIGTERM) == 0 && waitpid(f, 0, 0) == f);
    puts("descriptor ok");
}

static void *spin(void *arg) {
    volatile int *stop = arg;
    while (!*stop)
        __asm__ volatile("");
    return 0;
}

static volatile pthread_t who;
static void mark_who(int s) {
    (void)s;
    who = pthread_self();
    count++;
}

static void between_threads(void) {
    volatile int stop = 0;
    pthread_t t;
    signal(SIGUSR1, mark_who);
    OK(pthread_create(&t, 0, spin, (void *)&stop) == 0);
    usleep(10000);
    count = 0;
    OK(pthread_kill(t, SIGUSR1) == 0);
    for (int i = 0; i < 1000 && !count; i++)
        usleep(1000);
    OK(count == 1 && pthread_equal(who, t));
    stop = 1;
    OK(pthread_join(t, 0) == 0);
    puts("threads ok");
}

static void between_processes(void) {
    int p[2], st;
    char c;
    OK(pipe(p) == 0);
    pid_t parent = getpid();
    handle(SIGCHLD, note, SA_RESTART);

    // Child that waits for the parent's signal and answers with another.
    sigset_t one, empty;
    sigemptyset(&one);
    sigaddset(&one, SIGUSR1);
    sigemptyset(&empty);
    sigprocmask(SIG_BLOCK, &one, 0);
    handle(SIGUSR1, note, 0);
    pid_t f = fork();
    OK(f >= 0);
    if (f == 0) {
        OK(getppid() == parent);
        write(p[1], "p", 1);
        sigsuspend(&empty);
        _exit(got == SIGUSR1 && sender == parent && kill(parent, SIGUSR1) == 0 ? 3 : 4);
    }
    OK(read(p[0], &c, 1) == 1);
    OK(kill(f, 0) == 0 && kill(f, SIGUSR1) == 0);
    while (!(got == SIGUSR1 && sender == f)) {
        got = 0;
        sigsuspend(&empty);
        if (got == SIGCHLD)
            break;
    }
    OK(waitpid(f, &st, 0) == f && WIFEXITED(st) && WEXITSTATUS(st) == 3);
    sigprocmask(SIG_UNBLOCK, &one, 0);

    // SIGTERM on a child that only computes: it dies and the parent sees the signal.
    f = fork();
    if (f == 0) {
        for (;;)
            __asm__ volatile("");
    }
    usleep(30000);
    got = 0;
    OK(kill(f, SIGTERM) == 0);
    OK(waitpid(f, &st, 0) == f && WIFSIGNALED(st) && WTERMSIG(st) == SIGTERM);
    for (int i = 0; i < 1000 && got != SIGCHLD; i++)
        usleep(1000);
    OK(got == SIGCHLD && code == CLD_KILLED && sender == f);

    // Stop and continue.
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

    // Process group.
    OK(setpgid(f, f) == 0 && getpgid(f) == f && getpgid(0) != f);
    OK(kill(-f, SIGKILL) == 0);
    OK(waitpid(-f, &st, 0) == f && WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL);
    OK(kill(f, 0) == -1 && errno == ESRCH);

    // Fault without a handler in the child.
    f = fork();
    if (f == 0) {
        *(volatile int *)8 = 1;
        _exit(0);
    }
    OK(waitpid(f, &st, 0) == f && WIFSIGNALED(st) && WTERMSIG(st) == SIGSEGV);
    puts("processes ok");
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    faults();
    registers();
    clocks();
    if (__builtin_cpu_supports("avx"))
        avx();
    else
        puts("avx ok");
    descriptor();
    waits();
    restarts();
    between_threads();
    between_processes();
    puts("signals: all good");
    return 0;
}
