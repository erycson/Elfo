// Virtual permissions: "create" sets modes and owners; "read" shows what persisted; "fork" checks
// that a child sees (and sets) permissions of the tree.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static void show(const char *p) {
    struct stat s;
    if (lstat(p, &s) < 0) { printf("%s=error\n", p); return; }
    printf("%s=%o %u %u\n", p, s.st_mode & 07777, s.st_uid, s.st_gid);
}

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    umask(022);
    if (!strcmp(argv[1], "create")) {
        int fd = open("/private", O_CREAT | O_WRONLY, 0600);
        close(fd);
        fd = open("/common", O_CREAT | O_WRONLY, 0644);
        close(fd);
        fd = open("/exec", O_CREAT | O_WRONLY, 0755);
        close(fd);
        mkdir("/dir700", 0700);
        mkdir("/dir755", 0755);
        mkfifo("/fifo", 0640);
        fd = open("/owner", O_CREAT | O_WRONLY, 0644);
        close(fd);
        chown("/owner", 1000, 100);
        chmod("/exec", 04711);
        rename("/private", "/renamed");
        link("/common", "/hard");
        chmod("/hard", 0444);
    } else if (!strcmp(argv[1], "missing")) {
        // As another user: what is not there is ENOENT; creating in a root folder is EACCES.
        mkdir("/etc", 0755);
        if (setgid(1000) || setuid(999)) return 3;
        int r = open("/etc/nope", O_RDONLY);
        printf("read=%d\n", r < 0 ? errno : 0);
        r = open("/etc/new", O_CREAT | O_WRONLY, 0644);
        printf("create=%d\n", r < 0 ? errno : 0);
        // A folder that exists is EEXIST even where creating would not be allowed.
        r = mkdir("/etc", 0755);
        printf("mkdir=%d\n", r < 0 ? errno : 0);
    } else if (!strcmp(argv[1], "read")) {
        const char *l[] = {"/renamed", "/common", "/hard", "/exec", "/dir700", "/dir755", "/fifo", "/owner"};
        for (unsigned i = 0; i < sizeof l / sizeof *l; i++) show(l[i]);
    } else if (!strcmp(argv[1], "fork")) {
        int fd = open("/f", O_CREAT | O_WRONLY, 0640);
        close(fd);
        pid_t p = fork();
        if (p == 0) { chmod("/f", 0600); chown("/f", 5, 6); _exit(0); }
        int st;
        waitpid(p, &st, 0);
        show("/f");
    }
    return 0;
}
