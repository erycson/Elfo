// File and system operations inside the directory given in argv[1] (empty at the start).
// Prints only the checks that fail; the last line is "end <failures>".
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/sysinfo.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/vfs.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>

static int failures;

#define OK(c)                                                             \
    do {                                                                  \
        if (!(c)) {                                                       \
            printf("failed line %d: %s (errno %d)\n", __LINE__, #c, errno); \
            failures++;                                                     \
        }                                                                 \
    } while (0)
#define ERR(call, e)                 \
    do {                             \
        errno = 0;                   \
        OK((call) == -1 && errno == (e)); \
    } while (0)

static void names(void) {
    struct stat a, b;
    char buf[64] = {0};
    int fd = open("a", O_WRONLY | O_CREAT | O_EXCL, 0640);
    OK(fd >= 0);
    OK(write(fd, "abc", 3) == 3);
    OK(close(fd) == 0);
    OK(stat("a", &a) == 0 && (a.st_mode & 07777) == 0640 && a.st_size == 3);
    OK(mkdir("d", 0750) == 0);
    ERR(mkdir("d", 0750), EEXIST);
    OK(rename("a", "d/b") == 0);
    ERR(stat("a", &a), ENOENT);
    ERR(rmdir("d"), ENOTEMPTY);
    ERR(unlink("d"), EISDIR);
    OK(symlink("d/b", "l") == 0);
    OK(readlink("l", buf, sizeof buf) == 3 && memcmp(buf, "d/b", 3) == 0);
    OK(lstat("l", &a) == 0 && S_ISLNK(a.st_mode));
    OK(stat("l", &a) == 0 && S_ISREG(a.st_mode) && a.st_size == 3);
    ERR(open("l", O_RDONLY | O_NOFOLLOW), ELOOP);
    OK(link("d/b", "h") == 0);
    OK(stat("h", &a) == 0 && stat("d/b", &b) == 0 && a.st_ino == b.st_ino && a.st_nlink == 2);
    OK(chmod("h", 0700) == 0 && stat("d/b", &b) == 0 && (b.st_mode & 07777) == 0700);
    OK(chown("h", 5, 7) == 0 && stat("h", &a) == 0 && a.st_uid == 5 && a.st_gid == 7);
    struct timespec t[2] = {{100, 0}, {200, 5000}};
    OK(utimensat(AT_FDCWD, "h", t, 0) == 0);
    OK(stat("h", &a) == 0 && a.st_atime == 100 && a.st_mtime == 200 && a.st_mtim.tv_nsec == 5000);
    OK(access("h", X_OK) == 0);
    OK(chmod("h", 0600) == 0);
    ERR(access("h", X_OK), EACCES);
    OK(chdir("d") == 0);
    OK(getcwd(buf, sizeof buf) && strstr(buf, "/d"));
    OK(stat("../h", &a) == 0);
    OK(chdir("..") == 0);
    int dir = open("d", O_RDONLY | O_DIRECTORY);
    OK(dir >= 0);
    OK(fstatat(dir, "b", &a, 0) == 0);
    OK(renameat(dir, "b", AT_FDCWD, "c") == 0);
    OK(mkdirat(dir, "sub", 0700) == 0);
    OK(unlinkat(dir, "sub", AT_REMOVEDIR) == 0);
    OK(fchdir(dir) == 0 && chdir("..") == 0);
    OK(close(dir) == 0);
    OK(rmdir("d") == 0);
    OK(truncate("c", 10) == 0 && stat("c", &a) == 0 && a.st_size == 10);
    OK(syscall(SYS_renameat2, AT_FDCWD, "c", AT_FDCWD, "h", 1) == -1 && errno == EEXIST);
    OK(unlink("l") == 0 && unlink("h") == 0 && unlink("c") == 0);
    mode_t old_mask = umask(027);
    OK(creat("m", 0666) >= 0 && stat("m", &a) == 0 && (a.st_mode & 07777) == 0640);
    umask(old_mask);
    OK(unlink("m") == 0);
}

static void contents(void) {
    char buf[64] = {0};
    int fd = open("x", O_RDWR | O_CREAT, 0600);
    int y = open("y", O_RDWR | O_CREAT, 0600);
    OK(fd >= 0 && y >= 0);
    OK(write(fd, "0123456789", 10) == 10);
    off_t pos = 2;
    OK(sendfile(y, fd, &pos, 4) == 4 && pos == 6);
    int p[2];
    OK(pipe(p) == 0 && write(p[1], "x", 1) == 1);
    OK(sendfile(y, p[0], 0, 4) == -1 && errno == EINVAL && close(p[0]) == 0 && close(p[1]) == 0);
    off_t from = 6, to = 4;
    OK(copy_file_range(fd, &from, y, &to, 4, 0) == 4 && from == 10 && to == 8);
    OK(pread(y, buf, sizeof buf, 0) == 8 && memcmp(buf, "23456789", 8) == 0);
    OK(flock(fd, LOCK_EX) == 0 && flock(fd, LOCK_UN) == 0);
    OK(fsync(fd) == 0 && fdatasync(fd) == 0);
    OK(listxattr("x", buf, sizeof buf) == 0);
    ERR(getxattr("x", "user.a", buf, sizeof buf), ENODATA);
    ERR(setxattr("x", "user.a", "1", 1, 0), EOPNOTSUPP);
    ERR(listxattr("missing", buf, sizeof buf), ENOENT);
    OK(close(fd) == 0 && close(y) == 0);
    OK(unlink("x") == 0 && unlink("y") == 0);
    // Nothing was left over.
    DIR *d = opendir(".");
    int n = 0;
    while (d && readdir(d)) n++;
    OK(n == 2);
    if (d) closedir(d);
}

static void system_calls(void) {
    char buf[8] = {1, 1, 1, 1, 1, 1, 1, 1};
    int z = open("/dev/zero", O_RDONLY);
    OK(z >= 0 && read(z, buf, 8) == 8 && buf[0] == 0 && buf[7] == 0);
    char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE, z, 0);
    OK(m != MAP_FAILED && m[0] == 0);
    int nul = open("/dev/null", O_WRONLY);
    OK(nul >= 0 && write(nul, "x", 1) == 1);
    struct statfs fs;
    OK(statfs(".", &fs) == 0 && fs.f_bsize == 4096 && fs.f_blocks > 0);
    struct sysinfo si;
    OK(sysinfo(&si) == 0 && si.totalram > 0 && si.mem_unit == 1);
    struct rusage ru;
    OK(getrusage(RUSAGE_SELF, &ru) == 0 && ru.ru_maxrss > 0);
    struct timespec t = {0, 1000000};
    OK(nanosleep(&t, 0) == 0);
    OK(clock_nanosleep(CLOCK_MONOTONIC, 0, &t, 0) == 0);
    OK(setpriority(PRIO_PROCESS, 0, 5) == 0 && getpriority(PRIO_PROCESS, 0) == 5);
    OK(getgroups(0, 0) == 0);
    OK(setuid(0) == 0);
    // Root can become another user and cannot come back; a child keeps the rest of the test unchanged.
    pid_t f = fork();
    if (f == 0) {
        uid_t r, e, s;
        int ok = setgid(1000) == 0 && setuid(1000) == 0 && getuid() == 1000 && geteuid() == 1000 &&
                 getgid() == 1000 && getresuid(&r, &e, &s) == 0 && r == 1000 && e == 1000 &&
                 s == 1000 && setuid(0) == -1 && errno == EPERM;
        _exit(ok ? 0 : 1);
    }
    int st = -1;
    OK(f > 0 && waitpid(f, &st, 0) == f && WIFEXITED(st) && WEXITSTATUS(st) == 0);
    ERR(waitpid(-1, 0, 0), ECHILD);
    OK(sched_yield() == 0);
}

// mmap while the file changes size, is truncated, discarded and deleted.
static void memory(void) {
    int fd = open("m", O_RDWR | O_CREAT, 0600);
    OK(fd >= 0);
    // Mapping past the end (here, an empty file) is allowed; access works once it grows.
    volatile char *p = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    OK(p != MAP_FAILED);
    OK(ftruncate(fd, 10) == 0);
    p[0] = 'a';
    OK(pwrite(fd, "z", 1, 70000) == 1);
    OK(p[70000] == 'z');
    OK(ftruncate(fd, 3) == 0);
    OK(p[0] == 'a' && p[5] == 0);

    int ro_fd = open("m", O_RDONLY);
    ERR((long)mmap(0, 4096, PROT_WRITE, MAP_SHARED, ro_fd, 0), EACCES);
    volatile char *q = mmap(0, 1 << 16, PROT_READ, MAP_SHARED, ro_fd, 0);
    OK(q != MAP_FAILED);
    OK(close(ro_fd) == 0);
    OK(lseek(fd, 9000, SEEK_SET) == 9000 && write(fd, "y", 1) == 1);
    OK(q[9000] == 'y' && p[9000] == 'y');

    char *copy = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    OK(copy != MAP_FAILED);
    copy[0] = 'X';
    OK(p[0] == 'a');
    OK(madvise(copy, 4096, MADV_DONTNEED) == 0 && copy[0] == 'a');

    OK(unlink("m") == 0);
    p[1] = 'b';
    OK(q[1] == 'b' && msync((void *)p, 4096, MS_SYNC) == 0);
    OK(ftruncate(fd, 1) == 0);
    OK(close(fd) == 0);
    OK(p[0] == 'a');
    OK(munmap(copy, 4096) == 0);
    OK(munmap((void *)q, 1 << 16) == 0);
    OK(munmap((void *)p, 1 << 20) == 0);
}

// Classic ring: reserves double and maps the same file twice, with MAP_FIXED.
static void ring(void) {
    const size_t g = 1 << 16;
    int fd = open("ring", O_RDWR | O_CREAT, 0600);
    OK(fd >= 0 && ftruncate(fd, g) == 0);
    char *base = mmap(0, 3 * g, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(base != MAP_FAILED);
    // The reservation is only a multiple of 4 KB on Linux; the second whole 64 KB block serves both.
    char *p = (char *)(((unsigned long)base + g - 1) & ~(g - 1));
    OK(mmap(p, g, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, 0) == p);
    OK(mmap(p + g, g, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, 0) == p + g);
    volatile char *v = p;
    memcpy(p + g - 2, "round", 5);
    OK(v[0] == 'u' && v[1] == 'n' && v[2] == 'd');
    char got[3] = {0};
    OK(pread(fd, got, 3, 0) == 3 && memcmp(got, "und", 3) == 0);
    OK(munmap(base, 3 * g) == 0);
    OK(close(fd) == 0 && unlink("ring") == 0);
}

// Mappings in 4 KB pages, as on Linux: no visible 64 KB blocks.
static void pages(void) {
    const size_t g = 4096;
    int fd = open("pg", O_RDWR | O_CREAT, 0600);
    OK(fd >= 0 && ftruncate(fd, 4 * g) == 0);
    OK(pwrite(fd, "one", 3, g) == 3 && pwrite(fd, "three", 5, 3 * g) == 5);
    char *base = mmap(0, 8 * g, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(base != MAP_FAILED);

    // A one-page ring, at two consecutive positions.
    volatile char *v = base + g;
    OK(mmap(base + g, g, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, g) == base + g);
    OK(mmap(base + 2 * g, g, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, g) == base + 2 * g);
    OK(v[0] == 'o' && v[g] == 'o');
    v[g - 1] = 'a';
    OK(v[2 * g - 1] == 'a');
    ERR((long)mmap(base + g, g, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0),
         EEXIST);
    OK(munmap(base, 8 * g) == 0);

    // Unmap only the middle: the ends stay tied to the file.
    char *m = mmap(0, 4 * g, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    OK(m != MAP_FAILED);
    OK(munmap(m + g, g) == 0);
    m[0] = 'z';
    m[3 * g] = 'T';
    char got[8] = {0};
    OK(pread(fd, got, 1, 0) == 1 && got[0] == 'z');
    OK(pread(fd, got, 5, 3 * g) == 5 && memcmp(got, "Three", 5) == 0);
    OK(mmap(m + g, g, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1,
            0) == m + g);
    OK(m[g] == 0);
    OK(munmap(m, 4 * g) == 0);

    // Private copy from any page: the write does not reach the file.
    char *c = mmap(0, 2 * g, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 3 * g);
    OK(c != MAP_FAILED && memcmp(c, "Three", 5) == 0);
    c[0] = 'X';
    OK(pread(fd, got, 1, 3 * g) == 1 && got[0] == 'T');

    // mremap: without MAYMOVE it does not move.
    char *r = mmap(0, 2 * g, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(r != MAP_FAILED);
    ERR((long)mremap(r, g, 2 * g, 0), ENOMEM);
    r[0] = 'r';
    char *moved = mremap(r, g, 64 * g, MREMAP_MAYMOVE);
    OK(moved != MAP_FAILED && moved[0] == 'r');
    OK(munmap(c, 2 * g) == 0);
    OK(close(fd) == 0 && unlink("pg") == 0);
}

int main(int argc, char **argv) {
    if (argc < 2 || chdir(argv[1]) != 0) {
        puts("no directory");
        return 2;
    }
    names();
    contents();
    system_calls();
    memory();
    ring();
    pages();
    printf("end %d\n", failures);
    return failures != 0;
}
