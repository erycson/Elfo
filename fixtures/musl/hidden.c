// A `syscall` where a program seems to have none: inside a constant, or among what looks like data,
// and jumped to. Whatever way the loader finds, it is the Linux one that runs, or a trap.
#define _GNU_SOURCE
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

typedef uint64_t (*fn)(void);

// Each in a page of its own: a constant with `syscall; ret` in it, and instructions with one in a
// distance, a displacement, a short number and across two of them.
__asm__(".text\n.balign 4096\n"
        "constant: movabs $0x9090c3050f909090, %rax\n ret\n"
        ".balign 4096\n"
        "shorter: cmpl $5, 0xf(%rdi)\n sete %al\n movzbl %al, %eax\n ret\n"
        ".balign 4096\n"
        // `mov eax, 0x0f000000` and `add eax, 0xc3`.
        "across: .byte 0xb8, 0, 0, 0, 0x0f, 0x05, 0xc3, 0, 0, 0, 0xc3\n"
        ".balign 4096\n"
        "table: .byte 0x0f, 0x05, 0xc3, 0x06, 0x06, 0x06, 0x06, 0x06\n"
        "beside: mov $7, %eax\n ret\n"
        ".balign 4096\n"
        // Six of them: more than the processor can watch.
        "many: .rept 6\n .byte 0x0f, 0x05, 0xc3, 0x06\n .endr\n"
        "beside_many: mov $7, %eax\n ret\n"
        ".balign 4096\n"
        // `mov ss, ecx`, after which the processor stops at nothing for one instruction.
        "blind: .byte 0x06, 0x8e, 0xd1, 0x0f, 0x05, 0xc3, 0x06, 0x06\n"
        "beside_blind: mov $7, %eax\n ret\n"
        ".balign 4096\n");
extern unsigned char constant[], shorter[], across[], table[], many[], blind[];
extern unsigned char beside[], beside_many[], beside_blind[];

static sigjmp_buf back;
static __thread int jumping;

static void trapped(int s) {
    (void)s;
    if (!jumping) _exit(3);
    siglongjmp(back, 1);
}

static int failed;

static void check(const char *name, const char *what, int ok) {
    printf("%s, %s: %s\n", name, what, ok ? "ok" : "FAILED");
    failed |= !ok;
}

// Goes to `at` asking for `getpid`.
static void go(const char *name, const void *at) {
    long out = SYS_getpid;
    long ss;
    __asm__("mov %%ss, %0" : "=r"(ss));
    jumping = 1;
    if (sigsetjmp(back, 1)) {
        jumping = 0;
        check(name, "trapped", 1);
        return;
    }
    const void *volatile to = at;
    register long r10 __asm__("r10") = 0;
    __asm__ volatile("call *%1" : "+a"(out) : "r"(to), "c"(ss), "r"(r10), "D"(0L), "S"(0L), "d"(0L)
                     : "r11", "r8", "r9", "memory");
    jumping = 0;
    check(name, "getpid", out == getpid());
}

static uint64_t call(const void *at, const void *with) {
    const void *volatile to = at;
    return ((uint64_t(*)(const void *))to)(with);
}

static int stop;

// In the page all the time, while others go to what is hidden in it.
static void *inside(void *page) {
    uint64_t sum = 0;
    while (!__atomic_load_n(&stop, __ATOMIC_RELAXED)) sum += call(page, 0) == 7;
    return (void *)sum;
}

// `ran`: what is hidden did, and from then on it is a `syscall`, not data nor part of something else.
static void own(int rounds, int ran) {
    struct { char pad[15]; int at; } __attribute__((packed)) five = {{0}, 5};
    int ok = 1;
    for (int i = 0; i < rounds; i++) {
        ok &= call(constant, 0) == 0x9090c3050f909090;
        ok &= ran || call(shorter, &five) == 1;
        ok &= (uint32_t)call(across, 0) == 0x0f0000c3;
        ok &= call(beside, 0) == 7 && call(beside_many, 0) == 7 && call(beside_blind, 0) == 7;
    }
    check("the program", "its own", ok);
    if (ran) return;
    int sum = 0;
    const unsigned char *volatile data = table;
    for (int i = 0; i < 8; i++) sum += data[i];
    check("table", "read", sum == 0x0f + 5 + 0xc3 + 5 * 6);
}

static void hidden(const char *when) {
    puts(when);
    go("constant", constant + 5);
    go("shorter", shorter + 2);
    go("across", across + 4);
    go("table", table);
    go("many", many + 8);
    go("blind", blind + 1);
}

static void made(const char *name, int prot) {
    puts(name);
    int rwx = prot & PROT_WRITE;
    unsigned char *m = mmap(0, 4096, PROT_READ | PROT_WRITE | (rwx ? PROT_EXEC : 0),
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memcpy(m, "\x48\xb8\x90\x90\x90\x0f\x05\xc3\x90\x90\xc3", 11);
    memcpy(m + 16, "\xb8\0\0\0\x0f\x05\xc3\0\0\0\xc3", 11);
    memcpy(m + 32, "\x0f\x05\xc3\6\6\6\6\6\xb8\7\0\0\0\xc3", 14);
    memcpy(m + 64, "\6\x8e\xd1\x0f\x05\xc3\6\6\xb8\7\0\0\0\xc3", 14);
    if (!rwx) mprotect(m, 4096, prot);
    int ok = 1;
    for (int i = 0; i < 300; i++) {
        ok &= call(m, 0) == 0x9090c3050f909090 && call(m + 40, 0) == 7;
        ok &= (uint32_t)call(m + 16, 0) == 0x0f0000c3 && call(m + 72, 0) == 7;
    }
    check(name, "its own", ok);
    ok = m[5] == 0x0f && m[6] == 5;
    check(name, "read", ok);
    go("constant", m + 5);
    go("across", m + 20);
    go("table", m + 32);
    go("blind", m + 65);
}

// Code that writes to its own page, on two threads: each such instruction runs there alone, while
// this one goes to what is hidden beside it.
static void *writes(void *at) {
    for (int i = 0; i < 1000; i++) call(at, 0);
    return 0;
}

static void written(void) {
    unsigned char *m = mmap(0, 4096, PROT_READ | PROT_WRITE | PROT_EXEC,
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    // `lock inc dword [m + 64]; ret`, and `syscall; ret`.
    memcpy(m, "\xf0\xff\x05\x39\0\0\0\xc3", 8);
    memcpy(m + 128, "\x0f\x05\xc3", 3);
    pthread_t t[2];
    for (int i = 0; i < 2; i++) pthread_create(&t[i], 0, writes, m);
    for (int i = 0; i < 50; i++) go("beside what writes", m + 128);
    for (int i = 0; i < 2; i++) pthread_join(t[i], 0);
    int n;
    memcpy(&n, m + 64, 4);
    check("written", "each time", n == 2000);
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    struct sigaction sa = {.sa_handler = trapped, .sa_flags = SA_NODEFER};
    sigaction(SIGTRAP, &sa, 0);
    sigaction(SIGILL, &sa, 0);
    sigaction(SIGSEGV, &sa, 0);
    // Before anything of the program ran in those pages, or after.
    int first = argc > 1 && !strcmp(argv[1], "first");
    if (!first) own(300, 0);
    hidden("run in its place");
    if (!first) own(300, 1);
    hidden("again");
    pthread_t t[3];
    unsigned char *pages[] = {beside, beside_many, beside_blind};
    for (int i = 0; i < 3; i++) pthread_create(&t[i], 0, inside, pages[i]);
    for (int i = 0; i < 20; i++) hidden("with others");
    __atomic_store_n(&stop, 1, __ATOMIC_RELAXED);
    for (int i = 0; i < 3; i++) pthread_join(t[i], 0);
    made("generated", PROT_READ | PROT_EXEC);
    made("generated and writable", PROT_READ | PROT_WRITE | PROT_EXEC);
    written();
    puts(failed ? "FAILED" : "all done");
    return failed;
}
