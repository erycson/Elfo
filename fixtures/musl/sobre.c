// Camada de nomes sobreposta: arquivo novo de volume com cache só na RAM até ser preciso.
// Cada modo confere o que o convidado vê; o que aparece (ou não) no disco quem confere é o teste.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include <dirent.h>
#include <sys/stat.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <time.h>

#define OK(c) do { if (!(c)) { printf("falhou linha %d: %s (errno %d)\n", __LINE__, #c, errno); return 1; } } while (0)

static void ms(int n) {
    struct timespec t = { n / 1000, (n % 1000) * 1000000L };
    nanosleep(&t, 0);
}

static int le_arq(const char *p, char *b, int n) {
    int fd = open(p, O_RDONLY);
    if (fd < 0) return -1;
    int r = read(fd, b, n);
    close(fd);
    return r;
}

static int cria(const char *p, const char *txt, int mode) {
    int fd = open(p, O_RDWR | O_CREAT | O_EXCL, mode);
    if (fd < 0) return -1;
    if (txt && write(fd, txt, strlen(txt)) < 0) return -1;
    return fd;
}

int main(int argc, char **argv) {
    OK(argc >= 3);
    const char *m = argv[1], *dir = argv[2];
    char p[256], q[256], b[8192];
    snprintf(p, sizeof p, "%s/a.tmp", dir);
    snprintf(q, sizeof q, "%s/b.txt", dir);

    if (!strcmp(m, "temp")) {
        char blk[5000];
        memset(blk, 'x', sizeof blk);
        int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0600);
        OK(fd >= 0 && write(fd, blk, sizeof blk) == sizeof blk);
        ms(400);
        OK(close(fd) == 0 && unlink(p) == 0);
        struct stat st;
        OK(stat(p, &st) < 0 && errno == ENOENT);
    } else if (!strcmp(m, "fica")) {
        int fd = cria(p, "ola", 0640);
        OK(fd >= 0 && close(fd) == 0);
    } else if (!strcmp(m, "confere")) {
        struct stat st;
        OK(stat(p, &st) == 0 && (st.st_mode & 07777) == 0640 && st.st_size == 3);
    } else if (!strcmp(m, "posicao")) {
        int fd = open(p, O_RDWR);
        OK(fd >= 0 && write(fd, "XYZ", 3) == 3);
        OK(lseek(fd, 0, SEEK_SET) == 0);
        OK(read(fd, b, 8) == 5 && !memcmp(b, "XYZlo", 5));
        OK(write(fd, "!", 1) == 1 && lseek(fd, 0, SEEK_CUR) == 6);
        close(fd);
    } else if (!strcmp(m, "caminho")) {
        // Operações por caminho levam o arquivo ao disco e continuam valendo depois.
        int fd = cria(p, "123456", 0644);
        OK(fd >= 0);
        OK(chmod(p, 0600) == 0);
        struct stat st;
        OK(stat(p, &st) == 0 && (st.st_mode & 07777) == 0600 && st.st_size == 6);
        OK(truncate(p, 2) == 0);
        OK(fstat(fd, &st) == 0 && st.st_size == 2);
        OK(le_arq(p, b, 8) == 2 && !memcmp(b, "12", 2));
        OK(link(p, q) == 0);
        OK(stat(q, &st) == 0 && st.st_nlink == 2);
        OK(pwrite(fd, "ab", 2, 2) == 2);
        OK(unlink(p) == 0);
        OK(le_arq(q, b, 8) == 4 && !memcmp(b, "12ab", 4));
        close(fd);
    } else if (!strcmp(m, "scm")) {
        int sv[2];
        OK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
        int fd = open(p, O_RDWR | O_CREAT | O_EXCL, 0644);
        OK(fd >= 0 && write(fd, "ola", 3) == 3);
        char cm[CMSG_SPACE(sizeof(int))];
        memset(cm, 0, sizeof cm);
        struct iovec iov = { "x", 1 };
        struct msghdr mh = { 0 };
        mh.msg_iov = &iov; mh.msg_iovlen = 1;
        mh.msg_control = cm; mh.msg_controllen = sizeof cm;
        struct cmsghdr *h = CMSG_FIRSTHDR(&mh);
        h->cmsg_level = SOL_SOCKET; h->cmsg_type = SCM_RIGHTS; h->cmsg_len = CMSG_LEN(sizeof(int));
        memcpy(CMSG_DATA(h), &fd, sizeof(int));
        OK(sendmsg(sv[0], &mh, 0) == 1);
        char x;
        struct iovec iv2 = { &x, 1 };
        struct msghdr m2 = { 0 };
        char cm2[CMSG_SPACE(sizeof(int))];
        m2.msg_iov = &iv2; m2.msg_iovlen = 1; m2.msg_control = cm2; m2.msg_controllen = sizeof cm2;
        OK(recvmsg(sv[1], &m2, 0) == 1);
        struct cmsghdr *r = CMSG_FIRSTHDR(&m2);
        OK(r && r->cmsg_type == SCM_RIGHTS);
        int rec;
        memcpy(&rec, CMSG_DATA(r), sizeof(int));
        OK(pwrite(rec, "XY", 2, 1) == 2);
        OK(pread(fd, b, 8, 0) == 3 && !memcmp(b, "oXY", 3));
        close(rec); close(fd);
    } else if (!strcmp(m, "idade")) {
        int fd = cria(p, "abc", 0644);
        OK(fd >= 0);
        ms(2200);
        close(fd);
    } else if (!strcmp(m, "fsync")) {
        int fd = cria(p, "dur", 0644);
        OK(fd >= 0 && fsync(fd) == 0);
        ms(600);
        close(fd);
    } else if (!strcmp(m, "pos")) {
        int fd = open(p, O_RDWR | O_CREAT | O_EXCL, 0644);
        OK(fd >= 0 && write(fd, "abc", 3) == 3);
        int d = dup(fd);
        OK(d >= 0 && fsync(fd) == 0);
        OK(write(d, "def", 3) == 3);
        OK(lseek(fd, 0, SEEK_CUR) == 6);
        OK(lseek(fd, 0, SEEK_SET) == 0);
        OK(read(fd, b, 8) == 6 && !memcmp(b, "abcdef", 6));
        struct stat st;
        OK(fstat(fd, &st) == 0 && st.st_size == 6);
        OK(le_arq(p, b, 8) == 6 && !memcmp(b, "abcdef", 6));
        close(fd);
        close(d);
    } else if (!strcmp(m, "renomeia")) {
        char velho[256];
        snprintf(velho, sizeof velho, "%s/existente.txt", dir);
        int fd = cria(p, "dados", 0644);
        OK(fd >= 0 && close(fd) == 0);
        OK(rename(p, q) == 0);
        struct stat st;
        OK(stat(p, &st) < 0 && errno == ENOENT);
        OK(stat(q, &st) == 0 && st.st_size == 5);
        OK(le_arq(q, b, 8) == 5 && !memcmp(b, "dados", 5));
        // Sobre um arquivo que já está no disco.
        fd = cria(p, "novo", 0644);
        OK(fd >= 0 && close(fd) == 0);
        OK(rename(p, velho) == 0);
        OK(le_arq(velho, b, 8) == 4 && !memcmp(b, "novo", 4));
    } else if (!strcmp(m, "excl")) {
        int fd = cria(p, "12345", 0644);
        OK(fd >= 0);
        OK(open(p, O_WRONLY | O_CREAT | O_EXCL, 0644) < 0 && errno == EEXIST);
        int t = open(p, O_WRONLY | O_TRUNC);
        OK(t >= 0);
        struct stat st;
        OK(fstat(fd, &st) == 0 && st.st_size == 0);
        int a = open(p, O_WRONLY | O_APPEND);
        OK(a >= 0 && write(a, "xy", 2) == 2 && write(t, "Z", 1) == 1);
        OK(le_arq(p, b, 8) == 2 && !memcmp(b, "Zy", 2));
        // Apagado, o descritor aberto continua valendo.
        OK(unlink(p) == 0);
        OK(open(p, O_RDONLY) < 0 && errno == ENOENT);
        OK(pwrite(fd, "hello", 5, 0) == 5);
        OK(pread(fd, b, 8, 0) == 5 && !memcmp(b, "hello", 5));
        close(fd); close(t); close(a);
    } else if (!strcmp(m, "dir")) {
        char sub[256], arq[256];
        snprintf(sub, sizeof sub, "%s/sub", dir);
        snprintf(arq, sizeof arq, "%s/sub/a", dir);
        OK(mkdir(sub, 0755) == 0);
        int fd = cria(arq, "x", 0644);
        OK(fd >= 0 && close(fd) == 0);
        DIR *d = opendir(sub);
        OK(d);
        int achou = 0;
        struct dirent *e;
        while ((e = readdir(d))) if (!strcmp(e->d_name, "a")) achou = 1;
        closedir(d);
        OK(achou);
        OK(rmdir(sub) < 0 && errno == ENOTEMPTY);
        OK(unlink(arq) == 0 && rmdir(sub) == 0);
    } else if (!strcmp(m, "mmap")) {
        int fd = open(p, O_RDWR | O_CREAT | O_EXCL, 0644);
        OK(fd >= 0 && ftruncate(fd, 4096) == 0);
        char *mp = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        OK(mp != MAP_FAILED);
        strcpy(mp, "mapeado");
        OK(msync(mp, 4096, MS_SYNC) == 0);
        OK(munmap(mp, 4096) == 0 && close(fd) == 0);
    } else if (!strcmp(m, "fork")) {
        int fd = open(p, O_RDWR | O_CREAT | O_EXCL, 0644);
        OK(fd >= 0 && write(fd, "pai", 3) == 3);
        pid_t f = fork();
        OK(f >= 0);
        if (f == 0) {
            write(fd, "-filho", 6);
            _exit(0);
        }
        int s;
        OK(waitpid(f, &s, 0) == f && WIFEXITED(s) && WEXITSTATUS(s) == 0);
        OK(lseek(fd, 0, SEEK_SET) == 0);
        OK(read(fd, b, 16) == 9 && !memcmp(b, "pai-filho", 9));
        close(fd);
    } else if (!strcmp(m, "stat")) {
        struct stat pai, a, c;
        snprintf(p, sizeof p, "%s/s.tmp", dir);
        OK(stat(dir, &pai) == 0);
        int fd = cria(p, "123456", 0640);
        OK(fd >= 0);
        OK(fstat(fd, &a) == 0 && stat(p, &c) == 0);
        OK(a.st_ino == c.st_ino && a.st_dev == c.st_dev && a.st_dev == pai.st_dev);
        OK(a.st_size == 6 && c.st_size == 6 && (c.st_mode & 07777) == 0640 && S_ISREG(c.st_mode));
        OK(c.st_nlink == 1);
        OK(access(p, R_OK) == 0);
        close(fd);
    } else if (!strcmp(m, "muitos")) {
        int n = atoi(argv[3]);
        char blk[1024];
        memset(blk, 'm', sizeof blk);
        struct timespec t0, t1;
        clock_gettime(CLOCK_MONOTONIC, &t0);
        for (int i = 0; i < n; i++) {
            snprintf(q, sizeof q, "%s/t%d.tmp", dir, i);
            int fd = open(q, O_RDWR | O_CREAT | O_EXCL, 0600);
            OK(fd >= 0 && write(fd, blk, sizeof blk) == sizeof blk);
            OK(close(fd) == 0 && unlink(q) == 0);
        }
        clock_gettime(CLOCK_MONOTONIC, &t1);
        printf("muitos_us %ld\n", (t1.tv_sec - t0.tv_sec) * 1000000L + (t1.tv_nsec - t0.tv_nsec) / 1000);
    } else if (!strcmp(m, "lista")) {
        // Cria um arquivo e lista a pasta (a listagem precisa mostrá-lo).
        int fd = cria(p, "l", 0644);
        OK(fd >= 0);
        DIR *d = opendir(dir);
        OK(d);
        int achou = 0;
        struct dirent *e;
        while ((e = readdir(d))) if (!strcmp(e->d_name, "a.tmp")) achou = 1;
        closedir(d);
        OK(achou);
        close(fd);
    } else {
        return 2;
    }
    puts("ok");
    return 0;
}
