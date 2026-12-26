// ptrace: one instruction at a time, and the ways to stop at one: an int3 written by the tracer and
// the debug registers.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

static long trace(long request, pid_t pid, long addr, long data) {
    long r = syscall(SYS_ptrace, request, pid, addr, data);
    return r < 0 ? -errno : r;
}

void path(void);
void turns(void);
long target(long);
void own_steps(void);
void watched(void);
extern const char path_call[], target_call[], after_write[];
volatile long place, other;
__asm__(
    ".text\n.globl path\npath:\n"
    "push %rbx\n"             // 0
    "mov $39, %eax\n"         // 1
    ".globl path_call\npath_call:\n"
    "syscall\n"               // 6
    "mov %rax, %rbx\n"        // 8
    "nop\n"                   // 11
    "mov $110, %eax\n"        // 12
    "syscall\n"               // 17
    "xor %eax, %eax\n"        // 19
    "jz 1f\n"                 // 21
    "nop\nnop\n"              // 23
    "1: pushf\n"              // 25
    "popf\n"                  // 26
    "nop\n"                   // 27
    "pop %rbx\n"              // 28
    "ret\n"                   // 29
    ".globl turns\nturns:\n"
    "mov $1000, %ecx\n"
    "1: dec %ecx\n"
    "jnz 1b\n"
    "mov $5, %ecx\n"
    "lea place(%rip), %rdi\nlea other(%rip), %rsi\n"
    "ret\n"
    ".globl target\ntarget:\n"
    "lea 1(%rdi), %rdi\n"
    "mov $39, %eax\n"
    ".globl target_call\ntarget_call:\n"
    "syscall\n"
    "mov %rdi, %rax\n"
    "ret\n"
    // It traps by itself after each of the three.
    ".globl own_steps\nown_steps:\n"
    "pushf\norl $0x100, (%rsp)\npopf\n"
    "nop\nnop\n"
    "pushf\nandl $~0x100, (%rsp)\npopf\n"
    "ret\n"
    ".globl watched\nwatched:\n"
    "movq $1, other(%rip)\n"
    "movq $1, place(%rip)\n"
    ".globl after_write\nafter_write:\n"
    "mov place(%rip), %rax\n"
    "ret\n");

static volatile int handled, trapped;
static void handler(int s) { handled += s; }
static void traps(int s) { trapped++; (void)s; }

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
    fflush(stdout);
    return 1;
}

static struct user_regs_struct regs(pid_t pid) {
    struct user_regs_struct r;
    trace(PTRACE_GETREGS, pid, 0, (long)&r);
    return r;
}

static siginfo_t info(pid_t pid) {
    siginfo_t i;
    memset(&i, 0, sizeof i);
    trace(PTRACE_GETSIGINFO, pid, 0, (long)&i);
    return i;
}

static void go(pid_t pid, const void *to) {
    trace(PTRACE_POKEUSER, pid, offsetof(struct user, regs.rip), (long)to);
}

static long peek(pid_t pid, const void *at) {
    long v = 0;
    trace(PTRACE_PEEKTEXT, pid, (long)at, (long)&v);
    return v;
}

static long debug(int n) { return offsetof(struct user, u_debugreg) + 8 * n; }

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

// Steps until `at`.
static int until(pid_t pid, const void *at) {
    int sig, n = 0;
    while (regs(pid).rip != (unsigned long)at) {
        trace(PTRACE_SINGLESTEP, pid, 0, 0);
        if (next(pid, &sig) || sig != SIGTRAP || n++ > 100000)
            return -1;
    }
    return n;
}

static void steps(void) {
    int sig;
    pid_t pid = start(path);
    printf("there %d", until(pid, path) > 0);
    for (int i = 0; i < 15; i++) {
        trace(PTRACE_SINGLESTEP, pid, 0, 0);
        if (next(pid, &sig))
            return;
        siginfo_t s = info(pid);
        struct user_regs_struct r = regs(pid);
        long at = r.rip - (long)path;
        if (at < 0 || at > 40) {
            printf(" out");
            break;
        }
        printf(" %ld", at);
        if (sig != SIGTRAP || s.si_code != TRAP_TRACE)
            printf(":%d/%d", sig, s.si_code);
        if ((long)s.si_addr != (long)r.rip)
            printf(" address %ld", (long)s.si_addr - (long)path);
        if (r.eflags & 0x100)
            printf(" flag");
    }
    unsigned long status = 0;
    trace(PTRACE_PEEKUSER, pid, debug(6), (long)&status);
    printf(" status %lx\n", status);
    // The `popf` made the flag its own, as the `pushf` had saved it.
    trace(PTRACE_CONT, pid, 0, 0);
    next(pid, &sig);
    printf("then %d\n", sig);
    kill(pid, SIGKILL);
    next(pid, &sig);

    pid = start(turns);
    until(pid, turns);
    int n = 0;
    while (regs(pid).rcx != 5) {
        trace(PTRACE_SINGLESTEP, pid, 0, 0);
        next(pid, &sig);
        n++;
    }
    printf("turns %d\n", n);
    // To a handler, whose first instruction is not done.
    trace(PTRACE_SINGLESTEP, pid, 0, SIGUSR1);
    next(pid, &sig);
    printf("handler %d code %d at %d", sig, info(pid).si_code, regs(pid).rip == (unsigned long)handler);
    printf(" steps %d\n", until(pid, (void *)peek(pid, (void *)regs(pid).rsp)));
    trace(PTRACE_CONT, pid, 0, 0);
    next(pid, &sig);
}

static void calls(void) {
    long sum = 0;
    for (int i = 0; i < 50; i++)
        sum += target(i);
    _exit(sum == 1275 ? 4 : 5);
}

// An int3 at `at`: each time it is got to, the instruction is done, and the int3 put back.
static void breakpoint(const char *what, const char *at) {
    int sig, n = 0;
    pid_t pid = start(calls);
    long was = peek(pid, at), with = (was & ~0xffL) | 0xcc;
    trace(PTRACE_POKETEXT, pid, (long)at, with);
    trace(PTRACE_CONT, pid, 0, 0);
    while (!next(pid, &sig)) {
        struct user_regs_struct r = regs(pid);
        if (sig != SIGTRAP || r.rip != (unsigned long)at + 1 || info(pid).si_code != 0x80 ||
            peek(pid, at) != with) {
            printf("%s signal %d at %ld\n", what, sig, (long)r.rip - (long)at);
            kill(pid, SIGKILL);
            return;
        }
        n++;
        trace(PTRACE_POKETEXT, pid, (long)at, was);
        go(pid, at);
        trace(PTRACE_SINGLESTEP, pid, 0, 0);
        next(pid, &sig);
        r = regs(pid);
        if (r.rip == (unsigned long)at || r.rip > (unsigned long)at + 8)
            printf("step to %ld\n", (long)r.rip - (long)at);
        if (n == 50)
            printf("%s %d times ", what, n);
        else
            trace(PTRACE_POKETEXT, pid, (long)at, with);
        trace(PTRACE_CONT, pid, 0, 0);
    }
}

static void watch(void) {
    for (int i = 0; i < 3; i++) {
        watched();
        target(i);
        write(-1, (void *)&place, 1);
    }
}

static void registers(void) {
    int sig;
    pid_t pid = start(watch);
    printf("bad %ld %ld %ld %ld", trace(PTRACE_POKEUSER, pid, debug(0), -8),
           trace(PTRACE_POKEUSER, pid, debug(4), 0), trace(PTRACE_POKEUSER, pid, debug(0), (long)&place + 4),
           trace(PTRACE_POKEUSER, pid, debug(7), 1 | 0x90000));
    unsigned long v = 1;
    trace(PTRACE_PEEKUSER, pid, debug(7), (long)&v);
    printf(" control %lx", v);
    trace(PTRACE_PEEKUSER, pid, debug(6), (long)&v);
    printf(" status %lx\n", v);
    // Writes of 8 bytes to `place`, and `target` when it runs.
    trace(PTRACE_POKEUSER, pid, debug(0), (long)&place);
    trace(PTRACE_POKEUSER, pid, debug(1), (long)target_call);
    printf("set %ld\n", trace(PTRACE_POKEUSER, pid, debug(7), 1 | 4 | 0x90000));
    trace(PTRACE_CONT, pid, 0, 0);
    while (!next(pid, &sig)) {
        trace(PTRACE_PEEKUSER, pid, debug(6), (long)&v);
        long rip = regs(pid).rip;
        printf("signal %d code %d status %lx at", sig, info(pid).si_code, v & 0xf);
        printf(rip == (long)after_write ? " the write\n" : rip == (long)target_call ? " the call\n" : " %lx\n",
               rip);
        trace(PTRACE_CONT, pid, 0, 0);
    }
}

static void itself(void) {
    signal(SIGTRAP, traps);
    own_steps();
    _exit(trapped);
}

int main(void) {
    int sig, n = 0;
    signal(SIGUSR1, handler);
    steps();
    breakpoint("start", (char *)target);
    breakpoint("call", target_call);
    breakpoint("after", target_call + 2);
    registers();
    pid_t pid = start(itself);
    trace(PTRACE_CONT, pid, 0, 0);
    while (!next(pid, &sig)) {
        n++;
        trace(PTRACE_CONT, pid, 0, sig);
    }
    printf("own %d\n", n);
    return 0;
}
