// ptrace: the stops at the start and at the end of each system call, and what the tracer changes
// there.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

#define SYSEMU 31
#define CALL_INFO 0x420e

struct info {
    uint8_t op, pad[3];
    uint32_t arch;
    uint64_t ip, sp;
    union {
        struct {
            uint64_t nr, args[6];
        } entry;
        struct {
            int64_t rval;
            uint8_t is_error;
        } exit;
    };
};

static long trace(long request, pid_t pid, long addr, void *data) {
    long r = syscall(SYS_ptrace, request, pid, addr, data);
    return r < 0 ? -errno : r;
}

static long call(long n, long a, long b, long c, long d, long e, long f) {
    register long r10 __asm__("r10") = d;
    register long r8 __asm__("r8") = e;
    register long r9 __asm__("r9") = f;
    long r;
    __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8), "r"(r9)
                     : "rcx", "r11", "memory");
    return r;
}

static void none(int s) { (void)s; }

// Waits for `pid`; 0 when it stopped, with the signal in `*sig`.
static int next(pid_t pid, int *sig) {
    int st = 0;
    if (waitpid(pid, &st, __WALL) != pid) {
        printf("wait %d\n", errno);
        exit(1);
    }
    if (WIFSTOPPED(st)) {
        *sig = WSTOPSIG(st);
        return 0;
    }
    if (WIFEXITED(st))
        printf("exit %d\n", WEXITSTATUS(st));
    else
        printf("killed %d\n", WTERMSIG(st));
    return 1;
}

static pid_t start(void (*what)(void)) {
    fflush(stdout);
    pid_t pid = fork();
    if (!pid) {
        trace(PTRACE_TRACEME, 0, 0, 0);
        kill(getpid(), SIGSTOP);
        what();
        _exit(0);
    }
    int sig;
    next(pid, &sig);
    return pid;
}

// Every stop of a known child, one by one.
static int ends[2];
static void known(void) {
    call(1000, 1, 2, 3, 4, 5, 6);
    call(SYS_write, ends[1], (long)"ab", 2, 0, 0, 0);
    call(SYS_close, -1, 0, 0, 0, 0, 0);
    signal(SIGUSR1, none);
    raise(SIGUSR1);
    if (!fork())
        _exit(9);
    int st;
    wait(&st);
    call(SYS_exit_group, WEXITSTATUS(st), 0, 0, 0, 0, 0);
}

static void show(int good) {
    pid_t pid = start(known);
    printf("options %ld\n", trace(PTRACE_SETOPTIONS, pid, 0, (void *)(long)(good ? 1 : 0)));
    int sig, expected = 1;
    long send = 0;
    for (;;) {
        trace(PTRACE_SYSCALL, pid, 0, (void *)send);
        send = 0;
        if (next(pid, &sig))
            return;
        struct user_regs_struct r;
        struct info i;
        siginfo_t si;
        memset(&i, 0, sizeof i);
        trace(PTRACE_GETREGS, pid, 0, &r);
        trace(PTRACE_GETSIGINFO, pid, 0, &si);
        unsigned long message = 9;
        trace(PTRACE_GETEVENTMSG, pid, 0, &message);
        long size = trace(CALL_INFO, pid, sizeof i, &i);
        if (sig != (SIGTRAP | (good ? 0x80 : 0))) {
            // That of the child comes when it ends.
            if (sig != SIGCHLD)
                printf("signal %d message %ld info %ld %d\n", sig, message, size, i.op);
            send = sig;
            continue;
        }
        if ((int)message != expected || si.si_code != sig || si.si_signo != SIGTRAP ||
            si.si_pid != pid)
            printf("message %ld code %d signal %d ", message, si.si_code, si.si_signo);
        if (good && (i.ip != r.rip || i.sp != r.rsp || i.arch != 0xC000003E || i.op != expected))
            printf("info %d arch %x ", i.op, i.arch);
        if (!good && (size != 24 || i.op))
            printf("info %ld %d ", size, i.op);
        if (expected == 1) {
            if ((long)r.rax != -ENOSYS)
                printf("rax %ld ", (long)r.rax);
            if (good && (size != 80 || i.entry.nr != r.orig_rax || i.entry.args[0] != r.rdi ||
                         i.entry.args[3] != r.r10 || i.entry.args[5] != r.r9))
                printf("start %ld nr %ld ", size, (long)i.entry.nr);
            if (r.orig_rax == 1000)
                printf("%ld(%ld, %ld, %ld, %ld, %ld, %ld)", (long)r.orig_rax, (long)r.rdi,
                       (long)r.rsi, (long)r.rdx, (long)r.r10, (long)r.r8, (long)r.r9);
            else
                printf("%ld", (long)r.orig_rax);
        } else {
            if (good && (size != 33 || i.exit.rval != (long)r.rax ||
                         i.exit.is_error != ((long)r.rax < 0 && (long)r.rax > -4096)))
                printf("end %ld value %ld ", size, (long)i.exit.rval);
            if ((long)r.rax > 2)
                printf(" = child orig %ld\n", (long)r.orig_rax);
            else
                printf(" = %ld orig %ld\n", (long)r.rax, (long)r.orig_rax);
        }
        expected = 3 - expected;
    }
}

static void loop(void) {
    for (int i = 0; i < 5000; i++)
        syscall(SYS_getppid);
}

static void count(void) {
    pid_t pid = start(loop);
    trace(PTRACE_SETOPTIONS, pid, 0, (void *)1);
    int sig, n = 0;
    for (;;) {
        trace(PTRACE_SYSCALL, pid, 0, 0);
        if (next(pid, &sig))
            break;
        n++;
    }
    printf("stops %d\n", n);
}

// What the tracer writes at the start and at the end.
static void victim(void) {
    char b[4] = "....";
    long other = call(SYS_getppid, 0, 0, 0, 0, 0, 0);
    printf("  number own %d\n", other == getpid());
    long n = call(SYS_write, ends[1], (long)"xyz", 3, 0, 0, 0);
    printf("  wrote %ld read %ld\n", n, (long)read(ends[0], b, 4));
    printf("  skipped %ld", call(SYS_close, 1, 0, 0, 0, 0, 0));
    printf(" open %d\n", fcntl(1, 1) >= 0);
    printf("  result %ld\n", call(SYS_getuid, 0, 0, 0, 0, 0, 0));
    fflush(stdout);
    call(SYS_getsid, 0, 0, 0, 0, 0, 0);
    printf("  after the signal\n");
    fflush(stdout);
}

static void change(void) {
    pid_t pid = start(victim);
    trace(PTRACE_SETOPTIONS, pid, 0, (void *)1);
    int sig, start = 1;
    long nr = 0, send = 0;
    for (;;) {
        trace(PTRACE_SYSCALL, pid, 0, (void *)send);
        send = 0;
        if (next(pid, &sig))
            return;
        struct user_regs_struct r;
        trace(PTRACE_GETREGS, pid, 0, &r);
        if (sig != (SIGTRAP | 0x80)) {
            printf("signal %d\n", sig);
            fflush(stdout);
            continue;
        }
        if (start) {
            nr = r.orig_rax;
            if (nr == SYS_getppid)
                r.orig_rax = SYS_getpid;
            else if (nr == SYS_write && r.rdi == (unsigned)ends[1])
                r.rdx = 1;
            else if (nr == SYS_close && r.rdi == 1)
                r.orig_rax = -1, r.rax = 55;
        } else if (nr == SYS_getuid)
            r.rax = 4242;
        else if (nr == SYS_getsid)
            send = SIGUSR2;
        trace(PTRACE_SETREGS, pid, 0, &r);
        start = !start;
    }
}

// The tracer does the system calls.
static void emulated(void) {
    long a = call(1234, 5, 0, 0, 0, 0, 0);
    long b = call(SYS_exit_group, 7, 0, 0, 0, 0, 0);
    call(4321, a, b, 0, 0, 0, 0);
}

static void emulate(void) {
    pid_t pid = start(emulated);
    int sig;
    for (int i = 0; i < 3; i++) {
        trace(SYSEMU, pid, 0, 0);
        if (next(pid, &sig))
            return;
        struct user_regs_struct r;
        trace(PTRACE_GETREGS, pid, 0, &r);
        printf("emulated %d %ld(%ld, %ld) rax %ld\n", sig, (long)r.orig_rax, (long)r.rdi, (long)r.rsi,
               (long)r.rax);
        r.rax = r.rdi * 2;
        trace(PTRACE_SETREGS, pid, 0, &r);
    }
    trace(PTRACE_CONT, pid, 0, 0);
    next(pid, &sig);
}

// `execve` ends in the new program.
static char *self;
static void other(void) { execl(self, self, "again", (char *)0); }

static void execs(void) {
    pid_t pid = start(other);
    trace(PTRACE_SETOPTIONS, pid, 0, (void *)1);
    int sig;
    long before = 0;
    for (int i = 0; i < 5; i++) {
        trace(PTRACE_SYSCALL, pid, 0, 0);
        if (next(pid, &sig))
            return;
        struct user_regs_struct r;
        trace(PTRACE_GETREGS, pid, 0, &r);
        printf("%d: %ld %ld%s\n", sig, (long)(i == 4 ? 0 : r.orig_rax), (long)(i == 4 ? 0 : r.rax),
               before == (long)r.rip ? " same place" : "");
        before = r.rip;
    }
    trace(PTRACE_CONT, pid, 0, 0);
    next(pid, &sig);
}

int main(int argc, char **argv) {
    if (argc > 1)
        return 21;
    self = argv[0];
    setvbuf(stdout, 0, _IOFBF, 1 << 16);
    pipe(ends);
    show(1);
    show(0);
    count();
    emulate();
    execs();
    // What the two before wrote there.
    char b[8];
    read(ends[0], b, 4);
    change();
    return 0;
}
