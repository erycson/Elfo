// What the loader stops at in code it did not prove must not show: the traps of the program itself
// arrive as they are while a page runs with the processor's breakpoints set ("own"), and what was
// opened does not outlive an `execve` ("exec"). "taken": somebody outside clears the registers.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <ucontext.h>
#include <unistd.h>

#define TF 0x100
typedef long (*fn)(void);

static int errors;

static void check(const char *name, int ok) {
    printf("%s %s\n", name, ok ? "ok" : "FAILED");
    fflush(stdout);
    errors += !ok;
}

// jmp +3; <syscall; ret, never reached>; mov eax, 39; syscall; ret
static const unsigned char some[] = {0xeb, 3, 0x0f, 0x05, 0xc3, 0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0xc3};

static unsigned char *generate(void) {
    unsigned char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memcpy(m, some, sizeof some);
    // xor eax, eax; inc eax; inc eax; ret
    memcpy(m + 64, "\x31\xc0\xff\xc0\xff\xc0\xc3", 7);
    mprotect(m, 4096, PROT_READ | PROT_EXEC);
    return m;
}

static long number(long nr, void *at) {
    __asm__ volatile("call *%1" : "+a"(nr) : "r"(at) : "rcx", "r11", "memory");
    return nr;
}

static int heat(unsigned char *m, int calls) {
    int ok = 1;
    long pid = getpid();
    for (int i = 0; i < calls; i++) ok &= ((fn)m)() == pid;
    return ok;
}

#define MOST 4096
static volatile int got, code, count;
static volatile unsigned long at[MOST], flags;
static void *volatile address;

static void handler(int s, siginfo_t *i, void *u) {
    ucontext_t *uc = u;
    got = s;
    code = i->si_code;
    address = i->si_addr;
    flags = uc->uc_mcontext.gregs[REG_EFL];
    if (count < MOST) at[count] = uc->uc_mcontext.gregs[REG_RIP];
    count++;
    if (s == SIGILL) uc->uc_mcontext.gregs[REG_RIP] += 2;
}

static void traps(const char *name) {
    char text[64];
    unsigned long here;

    got = count = 0;
    __asm__ volatile("lea 1f(%%rip), %0\n int3\n 1:" : "=r"(here));
    snprintf(text, sizeof text, "%s int3", name);
    check(text, got == SIGTRAP && count == 1 && code == SI_KERNEL && at[0] == here && !(flags & TF));

    got = count = 0;
    __asm__ volatile("lea 1f(%%rip), %0\n 1: ud2" : "=r"(here));
    snprintf(text, sizeof text, "%s ud2", name);
    check(text, got == SIGILL && count == 1 && code == ILL_ILLOPN && at[0] == here && (void *)here == address);

    // Each instruction after the one that sets the flag, the one that clears it included.
    unsigned long first, last;
    got = count = 0;
    __asm__ volatile(
        "lea 1f(%%rip), %0\n lea 2f(%%rip), %1\n"
        "pushfq\n orq $0x100, (%%rsp)\n popfq\n nop\n"
        "1: nop\n nop\n pushfq\n andq $~0x100, (%%rsp)\n popfq\n 2:"
        : "=&r"(first), "=&r"(last) : : "memory", "cc");
    snprintf(text, sizeof text, "%s steps", name);
    check(text, got == SIGTRAP && code == TRAP_TRACE && count == 6 && at[0] == first && at[1] == first + 1 &&
                    at[2] == first + 2 && at[5] == last);
    if (count != 6) printf("  %d steps, code %d, flags %lx\n", count, code, flags);
}

// Steps through `call`, and says how many were in the page of `m`.
static long steps(unsigned char *m, int from, int *inside) {
    long r;
    got = count = 0;
    __asm__ volatile(
        "pushfq\n orq $0x100, (%%rsp)\n popfq\n call *%1\n"
        "pushfq\n andq $~0x100, (%%rsp)\n popfq"
        : "=a"(r) : "r"(m + from) : "rcx", "r11", "memory", "cc");
    *inside = 0;
    for (int i = 0; i < count && i < MOST; i++) *inside += at[i] - (unsigned long)m < 4096;
    return r;
}

static int own(void) {
    struct sigaction a = {.sa_sigaction = handler, .sa_flags = SA_SIGINFO};
    sigaction(SIGTRAP, &a, 0);
    sigaction(SIGILL, &a, 0);
    traps("before");
    unsigned char *m = generate();
    check("heat", heat(m, 5000));
    traps("while");
    int inside;
    long r = steps(m, 64, &inside);
    check("in the page", r == 2 && inside == 4 && count == 8);
    if (count != 8) printf("  %ld, %d of %d\n", r, inside, count);
    // The one of the instruction after a system call is not seen in Linux either: the call and it
    // are one step.
    r = steps(m, 0, &inside);
    check("over a call", r == getpid() && inside == 3 && count == 7);
    if (count != 7) {
        printf("  %ld, %d of %d\n", r, inside, count);
        for (int i = 0; i < count && i < 12; i++) printf("  %lx\n", at[i] - (unsigned long)m);
    }
    // Steps right to where the processor stops for the loader.
    unsigned char *n = generate();
    check("heat", heat(n, 5000));
    r = SYS_gettid;
    got = count = 0;
    __asm__ volatile(
        "pushfq\n orq $0x100, (%%rsp)\n popfq\n call *%1\n"
        "pushfq\n andq $~0x100, (%%rsp)\n popfq"
        : "+a"(r) : "r"(n + 2) : "rcx", "r11", "memory", "cc");
    check("to what was not proven", r == getpid() && count == 5 && at[0] == (unsigned long)n + 2);
    if (count != 5) printf("  %ld, %d\n", r, count);
    got = 0;
    r = number(SYS_gettid, m + 2);
    check("reached", r == getpid() && !got);
    // The call that opens the page is the one that gets to those bytes.
    int ok = 1;
    for (int i = 0; i < 200; i++) {
        unsigned char *p = generate();
        ok &= heat(p, i) && number(SYS_gettid, p + 2) == getpid();
        munmap(p, 4096);
    }
    check("reached at any time", ok && !got);

    // As in a container, that has no such privilege: nobody else can set those registers.
    errno = 0;
    check("ptrace", ptrace(PTRACE_TRACEME, 0, 0, 0) == -1);
    printf("ptrace: %s\n", strerror(errno));
    // struct perf_event_attr of a breakpoint: type 5, size, ..., bp_type, bp_addr, bp_len.
    unsigned int attr[32] = {5, 128};
    attr[13] = 4;
    *(void **)&attr[14] = (void *)own;
    attr[16] = sizeof(long);
    errno = 0;
    check("perf_event_open", syscall(SYS_perf_event_open, attr, 0, -1, -1, 0) == -1);
    printf("perf_event_open: %s\n", strerror(errno));
    return errors;
}

static int taken(void) {
    struct sigaction a = {.sa_sigaction = handler, .sa_flags = SA_SIGINFO};
    sigaction(SIGILL, &a, 0);
    unsigned char *m = generate();
    check("heat", heat(m, 5000));
    getchar();
    // Any exception tells.
    __asm__ volatile("ud2");
    int ok = got == SIGILL && heat(m, 5000);
    check("reached", ok && number(SYS_gettid, m + 2) == getpid());
    return errors;
}

int main(int argc, char **argv) {
    const char *mode = argc > 1 ? argv[1] : "own";
    if (!strcmp(mode, "own")) return own();
    if (!strcmp(mode, "taken")) return taken();
    // "exec": several times over, in this process and in one that `fork` made.
    unsigned char *m = generate();
    check("heat", heat(m, 5000));
    int left = argc > 2 ? argv[2][0] - '0' : 3;
    if (left) {
        char next[2] = {'0' + left - 1, 0};
        pid_t child = left == 2 ? fork() : 0;
        if (!child) {
            execl("/proc/self/exe", argv[0], "exec", next, (char *)0);
            return 100;
        }
        int status = -1;
        waitpid(child, &status, 0);
        check("child", status == 0);
    }
    check("reached", number(SYS_gettid, m + 2) == getpid());
    return errors;
}
