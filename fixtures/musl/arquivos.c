// Operações de arquivo e de sistema dentro do diretório dado em argv[1] (vazio no começo).
// Imprime só as verificações que falham; a última linha é "fim <falhas>".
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

static int falhas;

#define OK(c)                                                             \
    do {                                                                  \
        if (!(c)) {                                                       \
            printf("falhou linha %d: %s (errno %d)\n", __LINE__, #c, errno); \
            falhas++;                                                     \
        }                                                                 \
    } while (0)
#define ERRO(chamada, e)             \
    do {                             \
        errno = 0;                   \
        OK((chamada) == -1 && errno == (e)); \
    } while (0)

static void nomes(void) {
    struct stat a, b;
    char buf[64] = {0};
    int fd = open("a", O_WRONLY | O_CREAT | O_EXCL, 0640);
    OK(fd >= 0);
    OK(write(fd, "abc", 3) == 3);
    OK(close(fd) == 0);
    OK(stat("a", &a) == 0 && (a.st_mode & 07777) == 0640 && a.st_size == 3);
    OK(mkdir("d", 0750) == 0);
    ERRO(mkdir("d", 0750), EEXIST);
    OK(rename("a", "d/b") == 0);
    ERRO(stat("a", &a), ENOENT);
    ERRO(rmdir("d"), ENOTEMPTY);
    ERRO(unlink("d"), EISDIR);
    OK(symlink("d/b", "l") == 0);
    OK(readlink("l", buf, sizeof buf) == 3 && memcmp(buf, "d/b", 3) == 0);
    OK(lstat("l", &a) == 0 && S_ISLNK(a.st_mode));
    OK(stat("l", &a) == 0 && S_ISREG(a.st_mode) && a.st_size == 3);
    ERRO(open("l", O_RDONLY | O_NOFOLLOW), ELOOP);
    OK(link("d/b", "h") == 0);
    OK(stat("h", &a) == 0 && stat("d/b", &b) == 0 && a.st_ino == b.st_ino && a.st_nlink == 2);
    OK(chmod("h", 0700) == 0 && stat("d/b", &b) == 0 && (b.st_mode & 07777) == 0700);
    OK(chown("h", 5, 7) == 0 && stat("h", &a) == 0 && a.st_uid == 5 && a.st_gid == 7);
    struct timespec t[2] = {{100, 0}, {200, 5000}};
    OK(utimensat(AT_FDCWD, "h", t, 0) == 0);
    OK(stat("h", &a) == 0 && a.st_atime == 100 && a.st_mtime == 200 && a.st_mtim.tv_nsec == 5000);
    OK(access("h", X_OK) == 0);
    OK(chmod("h", 0600) == 0);
    ERRO(access("h", X_OK), EACCES);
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
    mode_t velho = umask(027);
    OK(creat("m", 0666) >= 0 && stat("m", &a) == 0 && (a.st_mode & 07777) == 0640);
    umask(velho);
    OK(unlink("m") == 0);
}

static void conteudo(void) {
    char buf[64] = {0};
    int fd = open("x", O_RDWR | O_CREAT, 0600);
    int y = open("y", O_RDWR | O_CREAT, 0600);
    OK(fd >= 0 && y >= 0);
    OK(write(fd, "0123456789", 10) == 10);
    off_t pos = 2;
    OK(sendfile(y, fd, &pos, 4) == 4 && pos == 6);
    off_t de = 6, para = 4;
    OK(copy_file_range(fd, &de, y, &para, 4, 0) == 4 && de == 10 && para == 8);
    OK(pread(y, buf, sizeof buf, 0) == 8 && memcmp(buf, "23456789", 8) == 0);
    OK(flock(fd, LOCK_EX) == 0 && flock(fd, LOCK_UN) == 0);
    OK(fsync(fd) == 0 && fdatasync(fd) == 0);
    OK(listxattr("x", buf, sizeof buf) == 0);
    ERRO(getxattr("x", "user.a", buf, sizeof buf), ENODATA);
    ERRO(setxattr("x", "user.a", "1", 1, 0), EOPNOTSUPP);
    ERRO(listxattr("nada", buf, sizeof buf), ENOENT);
    OK(close(fd) == 0 && close(y) == 0);
    OK(unlink("x") == 0 && unlink("y") == 0);
    // Nada sobrou.
    DIR *d = opendir(".");
    int n = 0;
    while (d && readdir(d)) n++;
    OK(n == 2);
    if (d) closedir(d);
}

static void sistema(void) {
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
    ERRO(setuid(1000), EPERM);
    ERRO(waitpid(-1, 0, 0), ECHILD);
    OK(sched_yield() == 0);
}

int main(int argc, char **argv) {
    if (argc < 2 || chdir(argv[1]) != 0) {
        puts("sem diretorio");
        return 2;
    }
    nomes();
    conteudo();
    sistema();
    printf("fim %d\n", falhas);
    return falhas != 0;
}
