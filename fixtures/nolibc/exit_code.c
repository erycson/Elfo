/* Sem libc: imprime uma linha e sai com código 7 (testa o propagar do exit_group). */
__asm__(".globl _start\n_start:\n  xor %ebp, %ebp\n  mov %rsp, %rdi\n  and $-16, %rsp\n  call start_c\n  hlt\n");

static long syscall3(long n, long a, long b, long c) {
    long r;
    __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c) : "rcx", "r11", "memory");
    return r;
}

void start_c(long *sp) {
    (void)sp;
    static const char msg[] = "exit 7\n";
    syscall3(1, 1, (long)msg, sizeof msg - 1);
    syscall3(231, 7, 0, 0);
}
