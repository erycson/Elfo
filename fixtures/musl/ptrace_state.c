// ptrace: the registers of a stopped thread, and the memory of its process as the program has it.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

static long trace(long request, pid_t pid, long addr, long data) {
    long r = syscall(SYS_ptrace, request, pid, addr, data);
    return r < 0 ? -errno : r;
}

static long word(pid_t pid, const volatile void *at) {
    long v = 0;
    long r = trace(PTRACE_PEEKDATA, pid, (long)at, (long)&v);
    if (r)
        printf("[peek %ld]", r);
    return v;
}

static void stops(const char *what, pid_t pid) {
    int st = 0;
    waitpid(pid, &st, 0);
    if (WIFSTOPPED(st))
        printf("%s stop %d", what, WSTOPSIG(st));
    else if (WIFEXITED(st))
        printf("%s exit %d", what, WEXITSTATUS(st));
    else
        printf("%s killed %d", what, WTERMSIG(st));
}

// kill(edi, SIGUSR1) with known registers; returns what the code after it says.
long probe(long pid, const void *vectors, void *out);
extern const char probe_call[], probe_after[], probe_answer[], probe_other[];
__asm__(
    ".text\n.globl probe\nprobe:\n"
    "push %rbx\npush %rbp\npush %r12\npush %r13\npush %r14\npush %r15\npush %rdx\n"
    "movups (%rsi), %xmm3\nmovups 16(%rsi), %xmm15\n"
    "mov $0x1111, %ebx\nmov $0x2222, %ebp\nmov $0x3333, %r12d\nmov $0x4444, %r13d\n"
    "mov $0x5555, %r14d\nmov $0x6666, %r15d\nmov $0x7777, %r8d\nmov $0x8888, %r9d\n"
    "mov $0x9999, %r10d\nmov $0xaaaa, %edx\n"
    "mov $10, %esi\n"
    ".globl probe_call\nprobe_call:\n"
    "mov $62, %eax\n"
    "syscall\n"
    ".globl probe_after\nprobe_after:\n"
    "mov %rax, %rcx\n"
    ".globl probe_answer\nprobe_answer:\n"
    "mov $5, %eax\n"
    "jmp 1f\n"
    ".globl probe_other\nprobe_other:\n"
    "mov $77, %eax\n"
    "1:\n"
    "pop %rdx\n"
    "movups %xmm3, (%rdx)\nmovups %xmm15, 16(%rdx)\n"
    "mov %rbx, 32(%rdx)\nmov %r14, 40(%rdx)\nmov %rcx, 48(%rdx)\n"
    "pop %r15\npop %r14\npop %r13\npop %r12\npop %rbp\npop %rbx\n"
    "ret\n");

static const char fixed[] = "a constant";
static const char vectors[33] = "0123456789abcdefFEDCBA9876543210";
static char results[56];
static long *hidden;
static int ends[2];

static void none(int s) { (void)s; }

static void tracee(void) {
    trace(PTRACE_TRACEME, 0, 0, 0);
    for (int i = 0; i < 5; i++) {
        long r = probe(getpid(), vectors, results);
        printf("  probe %ld", r);
        printf(" vectors %.32s", results);
        long rcx = *(long *)(results + 48);
        printf(" rbx %lx r14 %lx", *(long *)(results + 32), *(long *)(results + 40));
        // What the call left there, when the copy of the answer was jumped over.
        printf(" rcx %ld\n", rcx == (long)probe_after ? 1000 : rcx);
        fflush(stdout);
    }
    char b = 0;
    signal(SIGUSR1, none);
    for (int i = 0; i < 2; i++) {
        kill(getpid(), SIGUSR2);
        long r = syscall(SYS_read, ends[0], &b, 1);
        printf("  read %ld %d\n", r, r < 0 ? errno : 0);
        fflush(stdout);
    }
    kill(getpid(), SIGUSR2);
    printf("  constant %s\n", fixed);
    fflush(stdout);
    _exit(3);
}

static void hex(const unsigned char *b, int n) {
    for (int i = 0; i < n; i++)
        printf("%02x", b[i]);
}

static void registers(pid_t pid) {
    struct user_regs_struct r, s;
    stops("first", pid);
    printf(" get %ld\n", trace(PTRACE_GETREGS, pid, 0, (long)&r));
    printf("rbx %lx rbp %lx r12 %lx r13 %lx r14 %lx r15 %lx r8 %lx r9 %lx r10 %lx\n", r.rbx,
           r.rbp, r.r12, r.r13, r.r14, r.r15, r.r8, r.r9, r.r10);
    printf("rdx %lx rsi %lx own %d rax %ld orig %ld cs %lx ss %lx ds %lx gs %lx\n", r.rdx,
           r.rsi, r.rdi == pid, r.rax, r.orig_rax, r.cs, r.ss, r.ds, r.gs_base);
    printf("rip %ld rcx %d flags %d stack %d fs %d\n", (long)r.rip - (long)probe_after,
           r.rcx == r.rip, (r.eflags & 0x202) == 0x202, r.r11 == r.eflags,
           r.fs_base == (unsigned long)__builtin_thread_pointer());
    long v = 0;
    trace(PTRACE_PEEKUSER, pid, offsetof(struct user, regs.rbp), (long)&v);
    printf("user %lx", v);
    printf(" odd %ld far %ld other %ld", trace(PTRACE_PEEKUSER, pid, 3, (long)&v),
           trace(PTRACE_PEEKUSER, pid, sizeof(struct user), (long)&v),
           trace(PTRACE_PEEKUSER, pid, sizeof(struct user) - 8, (long)&v));
    printf(" segment %ld %ld base %ld\n",
           trace(PTRACE_POKEUSER, pid, offsetof(struct user, regs.cs), 8),
           trace(PTRACE_POKEUSER, pid, offsetof(struct user, regs.cs), 0x33),
           trace(PTRACE_POKEUSER, pid, offsetof(struct user, regs.fs_base), -4096));

    memset(&s, 0, sizeof s);
    struct iovec io = {&s, sizeof s + 80};
    printf("set %ld len %zu same %d", trace(PTRACE_GETREGSET, pid, 1, (long)&io), io.iov_len,
           !memcmp(&r, &s, sizeof r));
    io.iov_len = 16;
    printf(" part %ld len %zu", trace(PTRACE_GETREGSET, pid, 1, (long)&io), io.iov_len);
    io.iov_len = 13;
    printf(" odd %ld none %ld\n", trace(PTRACE_GETREGSET, pid, 1, (long)&io),
           trace(PTRACE_GETREGSET, pid, 0x999, (long)&io));

    struct user_fpregs_struct f, g;
    printf("fp %ld", trace(PTRACE_GETFPREGS, pid, 0, (long)&f));
    printf(" xmm3 %.16s xmm15 %.16s cwd %x mxcsr %x", (char *)&f.xmm_space[12],
           (char *)&f.xmm_space[60], f.cwd, f.mxcsr);
    io = (struct iovec){&g, sizeof g};
    printf(" set %ld len %zu same %d\n", trace(PTRACE_GETREGSET, pid, 2, (long)&io), io.iov_len,
           !memcmp(&f, &g, 416));
    static unsigned char x[4096] __attribute__((aligned(64)));
    io = (struct iovec){x, sizeof x};
    long got = trace(PTRACE_GETREGSET, pid, 0x202, (long)&io);
    printf("extended %ld len %d parts %d same %d", got, io.iov_len >= 576 && io.iov_len % 8 == 0,
           (*(uint64_t *)(x + 512) & 3) == 3, !memcmp(&f, x, 416));
    // Another xmm3, by the whole; then xmm15 by the old way.
    memcpy(x + 160 + 48, "from the tracer!", 16);
    printf(" write %ld", trace(PTRACE_SETREGSET, pid, 0x202, (long)&io));
    io.iov_len -= 8;
    printf(" short %ld", trace(PTRACE_SETREGSET, pid, 0x202, (long)&io));
    trace(PTRACE_GETFPREGS, pid, 0, (long)&f);
    memcpy(&f.xmm_space[60], "by the old way..", 16);
    printf(" fp %ld", trace(PTRACE_SETFPREGS, pid, 0, (long)&f));
    f.mxcsr = 0x10000;
    printf(" bad %ld\n", trace(PTRACE_SETFPREGS, pid, 0, (long)&f));
    r.rbx = 0xb00;
    r.rax = -7;
    printf("write %ld", trace(PTRACE_SETREGS, pid, 0, (long)&r));
    printf(" one %ld\n", trace(PTRACE_POKEUSER, pid, offsetof(struct user, regs.r14), 0xe00));
    fflush(stdout);
    trace(PTRACE_CONT, pid, 0, 0);
}

static void code(pid_t pid) {
    unsigned char b[24];
    stops("second", pid);
    struct iovec to = {b, sizeof b}, from = {(void *)probe_call, sizeof b};
    for (int i = 0; i < 3; i++)
        ((long *)b)[i] = word(pid, probe_call + 8 * i);
    printf(" code ");
    hex(b, 24);
    memset(b, 0, sizeof b);
    printf("\nvm %zd ", process_vm_readv(pid, &to, 1, &from, 1, 0));
    hex(b, 24);
    char path[40];
    snprintf(path, sizeof path, "/proc/%d/mem", pid);
    int fd = open(path, O_RDWR);
    memset(b, 0, sizeof b);
    printf("\nfile %zd ", pread(fd, b, sizeof b, (off_t)probe_call));
    hex(b, 24);
    // The number that `probe` gives back: right after the call, in the same window.
    printf("\nat %d", lseek(fd, (off_t)probe_answer + 1, SEEK_SET) == (off_t)probe_answer + 1);
    printf(" write %zd", write(fd, "\x2a", 1));
    printf(" read %zd", read(fd, b, 4));
    printf(" now %d", lseek(fd, 0, SEEK_CUR) == (off_t)probe_answer + 6);
    printf(" end %ld", (long)lseek(fd, 0, SEEK_END) < 0 ? -errno : 0L);
    printf(" nothing %zd %d", pread(fd, b, 4, 16), errno);
    printf(" shows %lx\n", word(pid, probe_answer) & 0xffffffffff);
    close(fd);
    fflush(stdout);
    trace(PTRACE_CONT, pid, 0, 0);

    // The call itself is written over, and put back.
    stops("third", pid);
    long was = word(pid, probe_call);
    long other = 0x9090909090909090L;
    trace(PTRACE_POKETEXT, pid, (long)probe_call, other);
    printf(" over %lx", word(pid, probe_call));
    printf(" back %ld %d\n", trace(PTRACE_POKETEXT, pid, (long)probe_call, was),
           word(pid, probe_call) == was);
    // It goes on somewhere else.
    trace(PTRACE_POKEUSER, pid, offsetof(struct user, regs.rip), (long)probe_other);
    fflush(stdout);
    trace(PTRACE_CONT, pid, 0, 0);

    // A place inside the window of the call.
    stops("fourth", pid);
    trace(PTRACE_POKEUSER, pid, offsetof(struct user, regs.rip), (long)probe_answer);
    printf("\n");
    fflush(stdout);
    trace(PTRACE_CONT, pid, 0, 0);

    stops("fifth", pid);
    printf(" constant %.8s", (char *)&(long){word(pid, fixed)});
    long text;
    memcpy(&text, "changed!", 8);
    printf(" poke %ld", trace(PTRACE_POKEDATA, pid, (long)fixed, text));
    printf(" hidden %lx", word(pid, hidden));
    printf(" poke %ld", trace(PTRACE_POKEDATA, pid, (long)hidden, 0x77));
    printf(" now %lx", word(pid, hidden));
    printf(" nothing %ld %ld", trace(PTRACE_PEEKDATA, pid, 16, (long)&text),
           trace(PTRACE_POKEDATA, pid, 16, 1));
    printf(" own %s %lx\n", fixed, *(long *)vectors == 0x3736353433323130L ? 1L : 0L);
    fflush(stdout);
    trace(PTRACE_CONT, pid, 0, 0);
}

// A call interrupted by a signal: as the program will find it, and as the tracer wants it.
static void calls(pid_t pid) {
    struct user_regs_struct r;
    for (int i = 0; i < 2; i++) {
        stops(i ? "again" : "blocked", pid);
        trace(PTRACE_CONT, pid, 0, 0);
        usleep(100000);
        kill(pid, SIGUSR1);
        stops("", pid);
        trace(PTRACE_GETREGS, pid, 0, (long)&r);
        printf(" rax %ld orig %ld two %d\n", r.rax, r.orig_rax,
               (word(pid, (void *)(r.rip - 2)) & 0xffff) == 0x050f);
        fflush(stdout);
        if (i) {
            r.orig_rax = -1;
            r.rax = -4;
            trace(PTRACE_SETREGS, pid, 0, (long)&r);
        }
        trace(PTRACE_CONT, pid, 0, 0);
        if (!i) {
            usleep(50000);
            write(ends[1], "x", 1);
        }
    }
    stops("last", pid);
    printf("\n");
    fflush(stdout);
    trace(PTRACE_CONT, pid, 0, 0);
    stops("end", pid);
    printf("\n");
}

int main(void) {
    hidden = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    *hidden = 0x1234;
    mprotect(hidden, 4096, PROT_NONE);
    pipe(ends);
    fflush(stdout);
    pid_t pid = fork();
    if (!pid)
        tracee();
    registers(pid);
    code(pid);
    calls(pid);
    return 0;
}
