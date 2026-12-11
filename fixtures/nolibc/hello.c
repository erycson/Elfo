/* Sem libc: _start próprio e syscalls inline. Só write + exit_group. */
__asm__(".globl _start\n_start:\n  xor %ebp, %ebp\n  mov %rsp, %rdi\n  and $-16, %rsp\n  call start_c\n  hlt\n");

static long syscall3(long n, long a, long b, long c) {
    long r;
    __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c) : "rcx", "r11", "memory");
    return r;
}

static unsigned long slen(const char *s) {
    unsigned long n = 0;
    while (s[n]) n++;
    return n;
}

void start_c(long *sp) {
    (void)sp;
    const char *msg = "hello nolibc\n";
    syscall3(1, 1, (long)msg, (long)slen(msg));
    syscall3(231, 0, 0, 0);
}
