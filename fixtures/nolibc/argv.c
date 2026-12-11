/* Sem libc: imprime cada argv[i] (i >= 1) seguido de \n e sai com argc.
 * Lê argc/argv direto da pilha inicial, como o _start do kernel entrega. */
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
    long argc = sp[0];
    char **argv = (char **)(sp + 1);
    for (long i = 1; i < argc; i++) {
        syscall3(1, 1, (long)argv[i], (long)slen(argv[i]));
        syscall3(1, 1, (long)"\n", 1);
    }
    syscall3(231, argc, 0, 0);
}
