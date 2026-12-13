/* A runtime with tiny stacks (Go): a syscall may only use a few hundred bytes below rsp. */
__asm__(".globl _start\n_start:\n  xor %ebp, %ebp\n  and $-16, %rsp\n  call start_c\n  hlt\n");

#define SIZE 65536
#define TOP 32768
#define SPARE 512

static unsigned char area[SIZE] __attribute__((aligned(16)));

static long syscall3(long n, long a, long b, long c) {
    long r;
    __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c) : "rcx", "r11", "memory");
    return r;
}

/* write(1, msg, len) with rsp in the middle of `area`; the number stays next to the syscall. */
static void write_on_area(const char *msg, long len) {
    long r;
    register long saved __asm__("r12");
    __asm__ volatile("mov %%rsp, %0\n"
                     "mov %2, %%rsp\n"
                     "mov $1, %%eax\n"
                     "syscall\n"
                     "mov %0, %%rsp\n"
                     : "=&r"(saved), "=&a"(r)
                     : "r"(area + TOP), "D"(1L), "S"(msg), "d"(len)
                     : "rcx", "r11", "memory");
}

void start_c(void) {
    for (int i = 0; i < SIZE; i++) area[i] = 0xAA;
    for (int i = 0; i < 100; i++) write_on_area(".", 1);
    int dirty = 0;
    for (int i = 0; i < TOP - SPARE; i++) dirty += area[i] != 0xAA;
    syscall3(1, 1, (long)(dirty ? "\nstack overrun\n" : "\nstack intact\n"), dirty ? 15 : 14);
    syscall3(231, dirty != 0, 0, 0);
}
