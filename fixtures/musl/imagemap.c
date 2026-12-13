// Private mappings of a file that comes from the image (/big.bin: byte i is i * 7 % 251).
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int errors;
static void check(const char *name, int ok) {
    printf("%s %s\n", name, ok ? "ok" : "FAILED");
    errors += !ok;
}

static int same(const unsigned char *p, long off, long n) {
    for (long i = 0; i < n; i++)
        if (p[i] != (unsigned char)((off + i) * 7 % 251)) return 0;
    return 1;
}

int main(void) {
    int fd = open("/big.bin", O_RDONLY);
    struct stat st;
    fstat(fd, &st);
    long size = st.st_size, whole = (size + 4095) & ~4095L;
    unsigned char *p = mmap(0, whole, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    check("map", p != MAP_FAILED && same(p, 0, size));
    int zeros = 1;
    for (long i = size; i < whole; i++) zeros &= p[i] == 0;
    check("tail", zeros && whole > size);
    unsigned char *q = mmap(0, 8192, PROT_READ, MAP_PRIVATE, fd, 0x11000);
    check("offset", q != MAP_FAILED && same(q, 0x11000, 8192));
    p[100] = 'X';
    unsigned char c = 0;
    check("private", pread(fd, &c, 1, 100) == 1 && c == 100 * 7 % 251 && p[100] == 'X');
    fflush(stdout);
    pid_t child = fork();
    if (child == 0) {
        int ok = p[100] == 'X' && same(p + 0x20000, 0x20000, 4096) && same(q, 0x11000, 8192);
        p[101] = 'Y';
        unsigned char *r = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 0x21000);
        _exit(ok && r != MAP_FAILED && same(r, 0x21000, 4096) ? 0 : 1);
    }
    int status = -1;
    waitpid(child, &status, 0);
    check("fork", status == 0 && p[101] == 101 * 7 % 251);
    check("dontneed", madvise(p, 4096, MADV_DONTNEED) == 0 && same(p, 0, 4096));
    check("fixed", mmap(p + 0x3000, 4096, PROT_READ, MAP_PRIVATE | MAP_FIXED, fd, 0x8000) == p + 0x3000 &&
                       same(p + 0x3000, 0x8000, 4096) && same(p + 0x4000, 0x4000, 4096));
    // The content of the page itself is not compared: what looks like a syscall is rewritten.
    int rx = mprotect(p + 0x5000, 4096, PROT_READ | PROT_EXEC);
    check("exec", rx == 0 && same(p + 0x6000, 0x6000, 4096));
    check("unmap", munmap(p + 0x10000, 4096) == 0 && same(p + 0x11000, 0x11000, 4096) &&
                       same(p + 0xf000, 0xf000, 4096) && munmap(p, whole) == 0);
    int w = open("/big.bin", O_WRONLY);
    write(w, "changed", 7);
    unsigned char *n = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
    check("after_write", n != MAP_FAILED && !memcmp(n, "changed", 7) && same(n + 7, 7, 100));
    return errors != 0;
}
