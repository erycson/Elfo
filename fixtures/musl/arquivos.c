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
    // Root pode virar outro usuário e não volta; um filho para não mudar o resto do teste.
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
    ERRO(waitpid(-1, 0, 0), ECHILD);
    OK(sched_yield() == 0);
}

// mmap enquanto o arquivo muda de tamanho, é cortado, descartado e apagado.
static void memoria(void) {
    int fd = open("m", O_RDWR | O_CREAT, 0600);
    OK(fd >= 0);
    // Mapear além do fim (aqui, um arquivo vazio) é permitido; o acesso vale depois que cresce.
    volatile char *p = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    OK(p != MAP_FAILED);
    OK(ftruncate(fd, 10) == 0);
    p[0] = 'a';
    OK(pwrite(fd, "z", 1, 70000) == 1);
    OK(p[70000] == 'z');
    OK(ftruncate(fd, 3) == 0);
    OK(p[0] == 'a' && p[5] == 0);

    int so_le = open("m", O_RDONLY);
    ERRO((long)mmap(0, 4096, PROT_WRITE, MAP_SHARED, so_le, 0), EACCES);
    volatile char *q = mmap(0, 1 << 16, PROT_READ, MAP_SHARED, so_le, 0);
    OK(q != MAP_FAILED);
    OK(close(so_le) == 0);
    OK(lseek(fd, 9000, SEEK_SET) == 9000 && write(fd, "y", 1) == 1);
    OK(q[9000] == 'y' && p[9000] == 'y');

    char *copia = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    OK(copia != MAP_FAILED);
    copia[0] = 'X';
    OK(p[0] == 'a');
    OK(madvise(copia, 4096, MADV_DONTNEED) == 0 && copia[0] == 'a');

    OK(unlink("m") == 0);
    p[1] = 'b';
    OK(q[1] == 'b' && msync((void *)p, 4096, MS_SYNC) == 0);
    OK(ftruncate(fd, 1) == 0);
    OK(close(fd) == 0);
    OK(p[0] == 'a');
    OK(munmap(copia, 4096) == 0);
    OK(munmap((void *)q, 1 << 16) == 0);
    OK(munmap((void *)p, 1 << 20) == 0);
}

// Anel clássico: reserva o dobro e põe o mesmo arquivo duas vezes, com MAP_FIXED.
static void anel(void) {
    const size_t g = 1 << 16;
    int fd = open("anel", O_RDWR | O_CREAT, 0600);
    OK(fd >= 0 && ftruncate(fd, g) == 0);
    char *base = mmap(0, 3 * g, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(base != MAP_FAILED);
    // A reserva só é múltipla de 4 KB no Linux; o segundo bloco inteiro de 64 KB serve aos dois.
    char *p = (char *)(((unsigned long)base + g - 1) & ~(g - 1));
    OK(mmap(p, g, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, 0) == p);
    OK(mmap(p + g, g, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, 0) == p + g);
    volatile char *v = p;
    memcpy(p + g - 2, "volta", 5);
    OK(v[0] == 'l' && v[1] == 't' && v[2] == 'a');
    char lido[3] = {0};
    OK(pread(fd, lido, 3, 0) == 3 && memcmp(lido, "lta", 3) == 0);
    OK(munmap(base, 3 * g) == 0);
    OK(close(fd) == 0 && unlink("anel") == 0);
}

// Mapeamentos em páginas de 4 KB, como no Linux: sem blocos de 64 KB visíveis.
static void paginas(void) {
    const size_t g = 4096;
    int fd = open("pg", O_RDWR | O_CREAT, 0600);
    OK(fd >= 0 && ftruncate(fd, 4 * g) == 0);
    OK(pwrite(fd, "um", 2, g) == 2 && pwrite(fd, "tres", 4, 3 * g) == 4);
    char *base = mmap(0, 8 * g, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(base != MAP_FAILED);

    // Anel de uma página só, em duas posições seguidas.
    volatile char *v = base + g;
    OK(mmap(base + g, g, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, g) == base + g);
    OK(mmap(base + 2 * g, g, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, g) == base + 2 * g);
    OK(v[0] == 'u' && v[g] == 'u');
    v[g - 1] = 'a';
    OK(v[2 * g - 1] == 'a');
    ERRO((long)mmap(base + g, g, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0),
         EEXIST);
    OK(munmap(base, 8 * g) == 0);

    // Desmapear só o meio: as pontas continuam ligadas ao arquivo.
    char *m = mmap(0, 4 * g, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    OK(m != MAP_FAILED);
    OK(munmap(m + g, g) == 0);
    m[0] = 'z';
    m[3 * g] = 'T';
    char lido[4] = {0};
    OK(pread(fd, lido, 1, 0) == 1 && lido[0] == 'z');
    OK(pread(fd, lido, 4, 3 * g) == 4 && memcmp(lido, "Tres", 4) == 0);
    OK(mmap(m + g, g, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1,
            0) == m + g);
    OK(m[g] == 0);
    OK(munmap(m, 4 * g) == 0);

    // Cópia privada a partir de uma página qualquer: a escrita não chega ao arquivo.
    char *c = mmap(0, 2 * g, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 3 * g);
    OK(c != MAP_FAILED && memcmp(c, "Tres", 4) == 0);
    c[0] = 'X';
    OK(pread(fd, lido, 1, 3 * g) == 1 && lido[0] == 'T');

    // mremap: sem MAYMOVE não muda de lugar.
    char *r = mmap(0, 2 * g, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(r != MAP_FAILED);
    ERRO((long)mremap(r, g, 2 * g, 0), ENOMEM);
    r[0] = 'r';
    char *novo = mremap(r, g, 64 * g, MREMAP_MAYMOVE);
    OK(novo != MAP_FAILED && novo[0] == 'r');
    OK(munmap(c, 2 * g) == 0);
    OK(close(fd) == 0 && unlink("pg") == 0);
}

int main(int argc, char **argv) {
    if (argc < 2 || chdir(argv[1]) != 0) {
        puts("sem diretorio");
        return 2;
    }
    nomes();
    conteudo();
    sistema();
    memoria();
    anel();
    paginas();
    printf("fim %d\n", falhas);
    return falhas != 0;
}
