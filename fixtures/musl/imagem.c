#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <errno.h>

int main(int argc, char **argv) {
    char cwd[256];
    getcwd(cwd, sizeof cwd);
    printf("argc=%d", argc);
    for (int i = 0; i < argc; i++) printf(" [%s]", argv[i]);
    printf("\ncwd=%s\n", cwd);
    const char *a = getenv("APP");
    printf("APP=%s\n", a ? a : "(nulo)");
    printf("HOSTPATH=%s\n", getenv("USERPROFILE") ? "vazou" : "limpo");

    char buf[64] = {0};
    int fd = open("/etc/config", O_RDONLY);
    if (fd >= 0) { read(fd, buf, sizeof buf - 1); close(fd); }
    printf("config=%s", buf);

    fd = open("/etc/escrito", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    printf("rootfs_escreve=%s\n", fd >= 0 ? "ok" : strerror(errno));
    if (fd >= 0) { write(fd, "x", 1); close(fd); }

    fd = open("/dados/saida.txt", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    printf("volume_escreve=%s\n", fd >= 0 ? "ok" : strerror(errno));
    if (fd >= 0) { write(fd, "do convidado", 12); close(fd); }

    fd = open("/ro/entrada.txt", O_RDONLY);
    memset(buf, 0, sizeof buf);
    if (fd >= 0) { read(fd, buf, sizeof buf - 1); close(fd); }
    printf("ro_le=%s\n", buf);
    fd = open("/ro/novo.txt", O_WRONLY | O_CREAT, 0644);
    printf("ro_escreve=%s\n", fd >= 0 ? "ok" : strerror(errno));
    printf("ro_mkdir=%s\n", mkdir("/ro/d", 0755) == 0 ? "ok" : strerror(errno));
    printf("ro_unlink=%s\n", unlink("/ro/entrada.txt") == 0 ? "ok" : strerror(errno));
    return 7;
}
