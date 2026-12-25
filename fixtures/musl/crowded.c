// Generated code with the bytes of a `syscall` that is none, where nothing is free within reach of
// a jump: above it ("above"), or on both sides ("all"). "hot": the same code called over and over,
// then those very bytes run after all, by threads that were there and by new ones.
#define _GNU_SOURCE
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define GB (1UL << 30)
typedef long (*fn)(void);

static int check(const char *name, int ok) {
    printf("%s %s\n", name, ok ? "ok" : "FAILED");
    fflush(stdout);
    return !ok;
}

// jmp +3; <syscall; ret, never reached>; mov eax, 39; syscall; ret
static int generate(unsigned char *m) {
    static const unsigned char c[] = {0xeb, 3, 0x0f, 0x05, 0xc3, 0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0xc3};
    memcpy(m, c, sizeof c);
    return mprotect(m, 4096, PROT_READ | PROT_EXEC) == 0;
}

static void take(unsigned long a, unsigned long len) {
    void *p = mmap((void *)a, len, PROT_NONE,
                   MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE | MAP_FIXED_NOREPLACE, -1, 0);
    if (p == MAP_FAILED && len > 65536) {
        take(a, len / 2);
        take(a + len / 2, len / 2);
    }
}

static int crowded(int pages, int rounds, int both) {
    unsigned char *low = mmap(0, 4 * GB, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    unsigned char *code = mmap(0, pages * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    unsigned long at = (unsigned long)code & -65536UL;
    take(at + 65536, 2 * GB);
    take(at - 2 * GB, 2 * GB);
    // Free too, and seen first, but too far.
    munmap(low + (64 << 20), 64 << 20);
    if (!both) munmap(low + 3 * GB, 64 << 20);
    int ok = low != MAP_FAILED && code != MAP_FAILED;
    for (int i = 0; i < pages; i++) ok &= generate(code + i * 4096);
    long pid = getpid();
    for (int r = 0; r < rounds; r++)
        for (int i = 0; i < pages; i++) ok &= ((fn)(code + i * 4096))() == pid;
    return check("crowded", ok);
}

static unsigned char *hot;
static pthread_barrier_t ready;

static long number(long nr, void *at) {
    __asm__ volatile("call *%1" : "+a"(nr) : "r"(at) : "rcx", "r11", "memory");
    return nr;
}

static void *late(void *wait) {
    if (wait) {
        pthread_barrier_wait(&ready);
        pthread_barrier_wait(&ready);
    }
    long pid = getpid(), ok = 1;
    for (int i = 0; i < 100; i++) ok &= ((fn)hot)() == pid;
    // SYS_getppid.
    ok &= number(110, hot + 2) == getppid();
    return (void *)ok;
}

static int heat(void) {
    int ok = 1;
    hot = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    ok &= generate(hot);
    pthread_t first[4], then[4];
    pthread_barrier_init(&ready, 0, 5);
    for (int i = 0; i < 4; i++) pthread_create(&first[i], 0, late, &ready);
    pthread_barrier_wait(&ready);
    long pid = getpid();
    for (int i = 0; i < 100000; i++) ok &= ((fn)hot)() == pid;
    ok &= hot[2] == 0x0f && hot[3] == 0x05;
    int errors = check("hot", ok);
    pid_t child = fork();
    if (!child) _exit(late(0) != (void *)1);
    int status = -1;
    waitpid(child, &status, 0);
    errors += check("child", status == 0);
    pthread_barrier_wait(&ready);
    for (int i = 0; i < 4; i++) pthread_create(&then[i], 0, late, 0);
    ok = 1;
    for (int i = 0; i < 8; i++) {
        void *r;
        pthread_join(i < 4 ? first[i] : then[i - 4], &r);
        ok &= r == (void *)1;
    }
    return errors + check("reached", ok);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "above")) return crowded(64, 40, 0);
    if (argc > 1 && !strcmp(argv[1], "all")) return crowded(8, 500, 1);
    return heat();
}
