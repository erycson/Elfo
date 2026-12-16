// One segment for code and constants (rodata.ld), as older libraries are (libcudart): bytes in a
// constant that read as a `syscall` must stay as they are. Built without a libc.
static const unsigned char table[] = {0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
                                     0x90, 0x90, 0x90, 0x90, 0x0f, 0x05, 0x90, 0x0f, 0x05, 0xc3};
static long sys(long n, long a, long b, long c) {
    long r; __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c) : "rcx", "r11", "memory"); return r;
}
void _start(void) {
    const volatile unsigned char *p = table; char out[sizeof table * 2 + 1]; unsigned i;
    for (i = 0; i < sizeof table; i++) out[2*i] = "0123456789abcdef"[p[i] >> 4], out[2*i+1] = "0123456789abcdef"[p[i] & 15];
    out[2*i] = '\n'; sys(1, 1, (long)out, sizeof out); sys(60, 0, 0, 0);
}
