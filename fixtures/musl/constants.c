// Constants kept among the code, as OpenSSL keeps its table of P-256 points: the loader must not
// patch the bytes of them that read as a `syscall` or an `fs:` access, and the calls that are
// only found when they run must still work.
#define _GNU_SOURCE
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <ucontext.h>
#include <unistd.h>

// Each row has bytes no instruction starts with (06) on both sides of `mov eax, 1; syscall` and
// of `mov rax, fs:[0]`.
#define ROW                                                                          \
    ".byte 0x06,0x06,0x06,0x06, 0xb8,0x01,0,0,0, 0x0f,0x05, 0x06,0x06,0x06,0x06\n"  \
    ".byte 0x64,0x48,0x8b,0x04,0x25,0,0,0,0, 0x06,0x06,0x06,0x06\n"

// All of it reads as code: `mov eax, 39; syscall; ret` and `mov rax, fs:[0]; ret`.
#define CODE_ROW                              \
    ".byte 0xb8,39,0,0,0, 0x0f,0x05, 0xc3\n"  \
    ".byte 0x64,0x48,0x8b,0x04,0x25,0,0,0,0, 0xc3\n"

#define FUNCTION(name) ".type " name ",@function\n" name ":\n"

__asm__(".text\n"
        ".balign 4096\n"
        "table:\n" ROW ROW ROW ROW
        "table_end:\n"

        // A table that starts right where a function ends, and ends where the next one starts.
        // Nothing gives it a name.
        FUNCTION("edge") "mov $1, %eax\nret\n"
        "edge_table:\n" CODE_ROW CODE_ROW CODE_ROW CODE_ROW
        "edge_table_end:\n"
        FUNCTION("after") "mov $2, %eax\nret\n"

        // Constants inside a function, which jumps over them and also reads them.
        FUNCTION("pool")
        "mov pool_table(%rip), %rax\n"
        "jmp 1f\n"
        "pool_table:\n" CODE_ROW CODE_ROW
        "pool_table_end:\n"
        "1: ret\n"

        // Its `syscall` is only reached through a jump the loader cannot follow: rdi is the
        // distance of the block to run. The page has constants too, so it never runs as it is.
        ".balign 64\n"
        FUNCTION("computed")
        "push %rbx\n"
        "lea blocks(%rip), %rax\n"
        "add %rdi, %rax\n"
        "jmp *%rax\n"
        "blocks_table:\n" CODE_ROW
        "blocks_table_end:\n"
        "blocks:\n"
        "mov $39, %eax\n"
        "syscall\n"
        "mov %rax, %rbx\n"
        "call after\n"
        "lea -2(%rax,%rbx), %rax\n"
        "pop %rbx\n"
        "ret\n"
        "second:\n"
        "mov $12, %ecx\n"
        "xor %eax, %eax\n"
        "2: inc %eax\n"
        "dec %ecx\n"
        "jnz 2b\n"
        "pop %rbx\n"
        "ret\n"
        "third:\n"
        "mov $186, %eax\n"
        "syscall\n"
        "ud2\n"
        "pop %rbx\n"
        "ret\n"
        "code_end:\n"
        ".balign 4096\n"

        ".section .rodata\n"
        "copy:\n" ROW ROW ROW ROW
        "code_copy:\n" CODE_ROW CODE_ROW CODE_ROW CODE_ROW
        ".text\n");

extern const unsigned char table[], table_end[], copy[], code_copy[];
extern const unsigned char edge_table[], edge_table_end[], pool_table[], pool_table_end[];
extern const unsigned char blocks_table[], blocks_table_end[], blocks[], second[], third[];
int edge(void), after(void);
long pool(void), computed(long);

static size_t total, changed;

static void compare(const unsigned char *at, const unsigned char *end, const unsigned char *with) {
    for (size_t i = 0; i < (size_t)(end - at); i++) {
        total++;
        changed += ((volatile const unsigned char *)at)[i] != with[i];
    }
}

static void compare_all(void) {
    compare(table, table_end, copy);
    compare(edge_table, edge_table_end, code_copy);
    compare(pool_table, pool_table_end, code_copy);
    compare(blocks_table, blocks_table_end, code_copy);
}

static volatile long trapped;

static void illegal(int sig, siginfo_t *info, void *context) {
    greg_t *regs = ((ucontext_t *)context)->uc_mcontext.gregs;
    trapped = regs[REG_RIP] - (greg_t)third;
    regs[REG_RIP] += 2;
}

int main(void) {
    long pid = getpid();
    int calls = edge() == 1 && after() == 2 && memcmp(&(long){pool()}, code_copy, 8) == 0;
    int jumps = 1;
    for (int i = 0; i < 3; i++)
        jumps &= computed(0) == pid && computed(second - blocks) == 12;

    // A signal in such code names the place in the program.
    struct sigaction action = {.sa_sigaction = illegal, .sa_flags = SA_SIGINFO};
    sigaction(SIGILL, &action, 0);
    int signals = computed(third - blocks) == pid && trapped == 7;

    // Code made at run time, with a `syscall`, constants that read as one and a call through memory.
    unsigned char *made = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    static const unsigned char body[] = {0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0xc3};
    memcpy(made, code_copy, 72);
    memcpy(made + 72, body, sizeof body);
    mprotect(made, 4096, PROT_READ | PROT_EXEC);
    long (*made_call)(void) = (long (*)(void))(made + 72);
    int generated = made_call() == pid && made_call() == pid;
    compare(made, made + 72, code_copy);

    compare_all();
    printf("%zu of %zu constants changed\n", changed, total);
    printf("calls %d, jumps %d, signals %d, generated %d\n", calls, jumps, signals, generated);
    return changed != 0 || !(calls && jumps && signals && generated);
}
