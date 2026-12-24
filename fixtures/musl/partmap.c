// partmap: replaces and frees pieces of anonymous mappings, and checks that the rest of each one
// keeps its content and that the new piece is what was asked for.
// partmap exec PROGRAM: executes PROGRAM, which runs the checks.
// partmap zeros MB: writes MB MiB of zeros around a file mapped in the middle of a reservation.
// partmap reuse MB TIMES: fills and frees MB MiB in the middle of a mapping, TIMES times.
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define P 4096L
#define RW (PROT_READ | PROT_WRITE)
#define ANON (MAP_PRIVATE | MAP_ANONYMOUS)
#define CHECK(c) do { if (!(c)) { printf("line %d: %s\n", __LINE__, #c); exit(1); } } while (0)

static int file(void) {
    char page[P];
    int fd = open("/tmp/partmap", O_RDWR | O_CREAT | O_TRUNC, 0600);
    CHECK(fd >= 0);
    for (int i = 0; i < 4; i++) {
        memset(page, 'a' + i, P);
        CHECK(write(fd, page, P) == P);
    }
    return fd;
}

static char *filled(long pages) {
    char *m = mmap(0, pages * P, RW, ANON, -1, 0);
    CHECK(m != MAP_FAILED);
    for (long i = 0; i < pages; i++) memset(m + i * P, 1 + i % 100, P);
    return m;
}

static void intact(char *m, long from, long to) {
    for (long i = from; i < to; i++) CHECK(m[i * P] == 1 + i % 100 && m[i * P + P - 1] == 1 + i % 100);
}

static volatile int stop;
static void *hammer(void *at) {
    volatile long *n = at;
    long i = 0;
    while (!stop) {
        *n = ++i;
        if (*n != i) return (void *)1;
    }
    return 0;
}

static void checks(void) {
    int fd = file();
    // Freed at the start, in the middle and at the end, and anonymous memory put back there.
    char *m = filled(64);
    CHECK(munmap(m, P) == 0 && munmap(m + 20 * P, 4 * P) == 0 && munmap(m + 60 * P, 4 * P) == 0);
    intact(m, 1, 20);
    intact(m, 24, 60);
    CHECK(mmap(m + 20 * P, 4 * P, RW, ANON | MAP_FIXED, -1, 0) == m + 20 * P);
    CHECK(mmap(m + 30 * P, 4 * P, RW, ANON | MAP_FIXED, -1, 0) == m + 30 * P);
    for (long i = 0; i < 4 * P; i++) CHECK(m[20 * P + i] == 0 && m[30 * P + i] == 0);
    intact(m, 24, 30);
    intact(m, 34, 60);

    // A file over a piece, private and shared, with a read-only neighbor.
    CHECK(mprotect(m + 40 * P, P, PROT_READ) == 0);
    CHECK(mmap(m + 41 * P, 2 * P, RW, MAP_PRIVATE | MAP_FIXED, fd, P) == m + 41 * P);
    CHECK(mmap(m + 50 * P, 2 * P, RW, MAP_SHARED | MAP_FIXED, fd, 2 * P) == m + 50 * P);
    CHECK(m[41 * P] == 'b' && m[42 * P] == 'c' && m[50 * P] == 'c' && m[51 * P] == 'd');
    m[50 * P] = 'z';
    char c;
    CHECK(pread(fd, &c, 1, 2 * P) == 1 && c == 'z');
    intact(m, 24, 30);
    intact(m, 34, 41);
    intact(m, 43, 50);
    intact(m, 52, 60);
    int status;
    pid_t child = fork();
    if (child == 0) {
        intact(m, 43, 50);
        CHECK(munmap(m + 44 * P, P) == 0);
        intact(m, 45, 50);
        _exit(0);
    }
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    CHECK(munmap(m, 64 * P) == 0);

    // As the runtime of Go does: a large reservation opened piece by piece.
    long arena = 64L << 20, piece = 4L << 20;
    char *g = mmap(0, arena, PROT_NONE, ANON, -1, 0);
    CHECK(g != MAP_FAILED);
    for (long at = 0; at < arena; at += piece) {
        CHECK(mmap(g + at, piece, RW, ANON | MAP_FIXED, -1, 0) == g + at);
        g[at] = 5;
    }
    for (long at = 0; at < arena; at += piece) CHECK(g[at] == 5);
    CHECK(munmap(g, arena) == 0);

    // A block that shrinks and grows again.
    m = filled(64);
    CHECK(mremap(m, 64 * P, 10 * P, 0) == m);
    intact(m, 0, 10);
    m = mremap(m, 10 * P, 200 * P, MREMAP_MAYMOVE);
    CHECK(m != MAP_FAILED);
    intact(m, 0, 10);
    CHECK(m[10 * P] == 0 && m[199 * P] == 0);
    CHECK(munmap(m, 200 * P) == 0);

    // Another thread writes to the mapping while pieces of it become files.
    m = filled(256);
    pthread_t t;
    void *bad;
    CHECK(pthread_create(&t, 0, hammer, m) == 0);
    for (long i = 1; i < 128; i++)
        CHECK(mmap(m + (256 - i) * P, P, PROT_READ, MAP_PRIVATE | MAP_FIXED, fd, 0) != MAP_FAILED);
    stop = 1;
    CHECK(pthread_join(t, &bad) == 0 && bad == 0);
    intact(m, 1, 128);
    CHECK(m[200 * P] == 'a');
    puts("ok");
}

int main(int argc, char **argv) {
    if (argc > 2 && !strcmp(argv[1], "exec")) {
        execl(argv[2], argv[2], (char *)0);
        perror("exec");
        return 1;
    }
    if (argc > 2 && !strcmp(argv[1], "zeros")) {
        long n = atol(argv[2]) << 20;
        char *m = mmap(0, n, RW, ANON, -1, 0);
        CHECK(m != MAP_FAILED);
        CHECK(mmap(m + n / 2, P, RW, MAP_PRIVATE | MAP_FIXED, file(), 0) != MAP_FAILED);
        memset(m, 0, n);
        __asm__ volatile("" : : "r"(m) : "memory");
        sleep(1);
        puts("ok");
        return 0;
    }
    if (argc > 3 && !strcmp(argv[1], "reuse")) {
        long n = atol(argv[2]) << 20;
        char *m = mmap(0, n + 2 * P, RW, ANON, -1, 0);
        CHECK(m != MAP_FAILED);
        m[0] = m[n + P] = 1;
        for (int i = atoi(argv[3]); i > 0; i--) {
            CHECK(mmap(m + P, n, RW, ANON | MAP_FIXED, -1, 0) == m + P);
            memset(m + P, i & 1, n);
            CHECK(munmap(m + P, n) == 0);
        }
        CHECK(m[0] == 1 && m[n + P] == 1);
        puts("ok");
        return 0;
    }
    checks();
    return 0;
}
