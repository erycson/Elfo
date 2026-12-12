// Volume write cache: batched writes, coherence with the other operations and death
// without closing anything (recovery is checked by the test, in a second run).
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <signal.h>
#include <dirent.h>
#include <sys/stat.h>
#include <time.h>

#define OK(c) do { if (!(c)) { printf("failed line %d: %s\n", __LINE__, #c); return 1; } } while (0)

static int read_all(const char *p, char *b, int n) {
    int fd = open(p, O_RDONLY);
    if (fd < 0) return -1;
    int t = 0, r;
    while (t < n && (r = read(fd, b + t, n - t)) > 0) t += r;
    close(fd);
    return t;
}

static int write_file(const char *path, int n, int kill_it) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    OK(fd >= 0);
    char blk[1000];
    for (int i = 0; i < n; i++) {
        memset(blk, 'a' + i % 26, sizeof blk);
        OK(write(fd, blk, sizeof blk) == sizeof blk);
    }
    if (kill_it) kill(getpid(), SIGKILL);
    OK(close(fd) == 0);
    puts("ok");
    return 0;
}

static int coherence(const char *dir) {
    char a[128], a2[128], b[256];
    snprintf(a, sizeof a, "%s/a.txt", dir);
    snprintf(a2, sizeof a2, "%s/b.txt", dir);
    struct stat st;
    int fd = open(a, O_RDWR | O_CREAT | O_TRUNC, 0644);
    OK(fd >= 0);
    OK(write(fd, "hello", 5) == 5);
    OK(fstat(fd, &st) == 0 && st.st_size == 5);
    OK(lseek(fd, 0, SEEK_END) == 5);
    OK(pwrite(fd, "XY", 2, 1) == 2);
    OK(stat(a, &st) == 0 && st.st_size == 5);
    OK(pread(fd, b, 5, 0) == 5 && memcmp(b, "hXYlo", 5) == 0);
    OK(lseek(fd, 5, SEEK_SET) == 5);
    OK(write(fd, "!!", 2) == 2);
    OK(close(fd) == 0);
    fd = open(a, O_WRONLY | O_APPEND);
    OK(fd >= 0 && write(fd, "++", 2) == 2 && close(fd) == 0);
    OK(rename(a, a2) == 0);
    OK(read_all(a2, b, sizeof b) == 9 && memcmp(b, "hXYlo!!++", 9) == 0);
    fd = open(a2, O_WRONLY);
    OK(fd >= 0 && write(fd, "ZZ", 2) == 2);
    OK(ftruncate(fd, 1) == 0);
    OK(fstat(fd, &st) == 0 && st.st_size == 1);
    OK(close(fd) == 0);
    OK(read_all(a2, b, sizeof b) == 1 && b[0] == 'Z');
    OK(unlink(a2) == 0);
    OK(stat(a2, &st) != 0);
    // Many small files, a single batch.
    for (int i = 0; i < 50; i++) {
        char p[128];
        snprintf(p, sizeof p, "%s/m%d.txt", dir, i);
        fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        OK(fd >= 0);
        for (int j = 0; j < 10; j++) OK(write(fd, "0123456789", 10) == 10);
        OK(close(fd) == 0);
    }
    for (int i = 0; i < 50; i++) {
        char p[128];
        snprintf(p, sizeof p, "%s/m%d.txt", dir, i);
        OK(stat(p, &st) == 0 && st.st_size == 100);
    }
    // fsync writes to the destination; a read through another descriptor sees everything.
    snprintf(a, sizeof a, "%s/s.txt", dir);
    fd = open(a, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    OK(fd >= 0 && write(fd, "sync", 4) == 4 && fsync(fd) == 0);
    OK(read_all(a, b, sizeof b) == 4);
    close(fd);
    puts("coherent");
    return 0;
}

static int list(const char *dir) {
    DIR *d = opendir(dir);
    OK(d != NULL);
    struct dirent *e;
    while ((e = readdir(d))) puts(e->d_name);
    closedir(d);
    return 0;
}

static long now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000L + t.tv_nsec / 1000;
}

// Measurement: n writes of `size` bytes to one file, and n small files (create, write, close).
static int bench(const char *dir, int n, int size) {
    char p[128], *blk = calloc(1, size);
    snprintf(p, sizeof p, "%s/bench.bin", dir);
    long t0 = now_us();
    int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    OK(fd >= 0);
    for (int i = 0; i < n; i++) OK(write(fd, blk, size) == size);
    OK(close(fd) == 0);
    long t1 = now_us();
    for (int i = 0; i < n; i++) {
        snprintf(p, sizeof p, "%s/b%d.txt", dir, i);
        fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        OK(fd >= 0 && write(fd, blk, size) == size && close(fd) == 0);
    }
    long t2 = now_us();
    printf("writes=%ld us files=%ld us\n", t1 - t0, t2 - t1);
    return 0;
}

int main(int argc, char **argv) {
    if (argc >= 4 && !strcmp(argv[1], "write")) return write_file(argv[2], atoi(argv[3]), argc > 4);
    if (argc >= 3 && !strcmp(argv[1], "coherence")) return coherence(argv[2]);
    if (argc >= 3 && !strcmp(argv[1], "list")) return list(argv[2]);
    if (argc >= 5 && !strcmp(argv[1], "bench")) return bench(argv[2], atoi(argv[3]), atoi(argv[4]));
    puts("usage");
    return 2;
}
