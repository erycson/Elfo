/* A Linux system call, fork included, keeps the SIMD registers and mxcsr. Loads them, makes the
 * call with no C code in between and compares. */
#include <stdint.h>
#include <cpuid.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static uint64_t in[16][4], out[16][4];

#define ALL(M) M(0) M(1) M(2) M(3) M(4) M(5) M(6) M(7) M(8) M(9) M(10) M(11) M(12) M(13) M(14) M(15)
#define XMMS "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7", "xmm8", "xmm9", \
             "xmm10", "xmm11", "xmm12", "xmm13", "xmm14", "xmm15"
#define LDX(n) "movdqu " #n "*32(%[in]), %%xmm" #n "\n\t"
#define STX(n) "movdqu %%xmm" #n ", " #n "*32(%[out])\n\t"
#define LDY(n) "vmovdqu " #n "*32(%[in]), %%ymm" #n "\n\t"
#define STY(n) "vmovdqu %%ymm" #n ", " #n "*32(%[out])\n\t"

static long sse(long nr, uint32_t *csr) {
    uint32_t set = 0x7f80, initial = 0x1f80;
    long r;
    __asm__ volatile("ldmxcsr %[set]\n\t" ALL(LDX) "syscall\n\t" ALL(STX)
                     "stmxcsr %[got]\n\t"
                     "ldmxcsr %[initial]\n\t"
                     : "=a"(r), [got] "=m"(*csr)
                     : "a"(nr), [in] "r"(in), [out] "r"(out), [set] "m"(set), [initial] "m"(initial)
                     : "rcx", "r11", "memory", XMMS);
    return r;
}

static long avx(long nr) {
    long r;
    __asm__ volatile(ALL(LDY) "syscall\n\t" ALL(STY) "vzeroupper\n\t"
                     : "=a"(r)
                     : "a"(nr), [in] "r"(in), [out] "r"(out)
                     : "rcx", "r11", "memory", XMMS);
    return r;
}

/* Registers that differ, looking at the first `words` 64-bit words of each. */
static int differ(int words) {
    int bad = 0;
    for (int i = 0; i < 16; i++)
        bad += memcmp(in[i], out[i], words * 8) != 0;
    return bad;
}

static void report(const char *what, const char *set, int bad, uint32_t csr) {
    dprintf(1, "%s %s: %d registers differ, mxcsr %x\n", what, set, bad, csr);
}

/* With fork (57) the child reports and leaves first, then the parent reports. */
static void check(const char *what, long nr, int wide) {
    uint32_t csr = 0x7f80;
    memset(out, 0, sizeof out);
    long r = wide ? avx(nr) : sse(nr, &csr);
    if (nr == 57 && r == 0) {
        report("child", wide ? "ymm" : "xmm", differ(wide ? 4 : 2), csr);
        _exit(0);
    }
    if (nr == 57)
        waitpid(r, 0, 0);
    report(what, wide ? "ymm" : "xmm", differ(wide ? 4 : 2), csr);
}

static int has_avx(void) {
    unsigned a, b, c, d;
    return __get_cpuid(1, &a, &b, &c, &d) && (c >> 28 & 1) && (c >> 27 & 1);
}

int main(void) {
    for (int i = 0; i < 16; i++)
        for (int j = 0; j < 4; j++)
            in[i][j] = 0x1111111100000000ull * (j + 1) + i + 1;
    for (int wide = 0; wide <= has_avx(); wide++) {
        check("getpid", 39, wide);
        check("fork", 57, wide);
    }
    dprintf(1, "done\n");
    return 0;
}
