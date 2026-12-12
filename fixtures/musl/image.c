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
    printf("APP=%s\n", a ? a : "(null)");
    printf("HOSTPATH=%s\n", getenv("USERPROFILE") ? "leaked" : "clean");

    char buf[64] = {0};
    int fd = open("/etc/config", O_RDONLY);
    if (fd >= 0) { read(fd, buf, sizeof buf - 1); close(fd); }
    printf("config=%s", buf);

    fd = open("/etc/written", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    printf("rootfs_write=%s\n", fd >= 0 ? "ok" : strerror(errno));
    if (fd >= 0) { write(fd, "x", 1); close(fd); }

    fd = open("/data/output.txt", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    printf("volume_write=%s\n", fd >= 0 ? "ok" : strerror(errno));
    if (fd >= 0) { write(fd, "from the guest", 14); close(fd); }

    fd = open("/ro/input.txt", O_RDONLY);
    memset(buf, 0, sizeof buf);
    if (fd >= 0) { read(fd, buf, sizeof buf - 1); close(fd); }
    printf("ro_read=%s\n", buf);
    fd = open("/ro/new.txt", O_WRONLY | O_CREAT, 0644);
    printf("ro_write=%s\n", fd >= 0 ? "ok" : strerror(errno));
    printf("ro_mkdir=%s\n", mkdir("/ro/d", 0755) == 0 ? "ok" : strerror(errno));
    printf("ro_unlink=%s\n", unlink("/ro/input.txt") == 0 ? "ok" : strerror(errno));
    return 7;
}
