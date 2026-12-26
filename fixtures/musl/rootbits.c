// What root may do to files of others without the capabilities that pass over their permissions.
//   rootbits BASE: makes files there and prints what each set of capabilities is let do.
//   rootbits BASE there: with the capabilities it has, on what an earlier run left.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/capability.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

enum { CHOWN = 1 << 0, OVERRIDE = 1 << 1, SEARCH = 1 << 2, FOWNER = 1 << 3 };

static const char *said(long r) {
    if (r >= 0)
        return "ok";
    return errno == EACCES ? "EACCES" : errno == EPERM ? "EPERM" : strerror(errno);
}
#define SAY(what, call) (errno = 0, printf(" %s=%s", what, said(call)))

static void make(const char *name, int mode, int owner) {
    int fd = open(name, O_CREAT | O_WRONLY, 0600);
    if (fd < 0 || write(fd, "#!/none\n", 8) != 8 || fchown(fd, owner, owner) || fchmod(fd, mode))
        perror(name);
    close(fd);
}

static int opened(const char *name, int how) {
    int fd = open(name, how, 0600), e = errno;
    if (fd >= 0)
        close(fd);
    errno = e;
    return fd;
}

static int run(const char *name) {
    int st;
    pid_t p = fork();
    if (p == 0) {
        execl(name, name, (char *)0);
        _exit(errno == ENOENT ? 0 : errno);
    }
    waitpid(p, &st, 0);
    errno = WEXITSTATUS(st);
    return errno ? -1 : 0;
}

static void look(const char *caps) {
    struct stat s;
    printf("%s\n read:", caps);
    SAY("theirs", opened("theirs", O_RDONLY));
    SAY("shown", opened("shown", O_RDONLY));
    SAY("mine", opened("mine", O_RDONLY));
    SAY("closed", opened("closed", O_RDONLY));
    SAY("shut", opened("shut", O_RDONLY | O_DIRECTORY));
    SAY("shut/in", opened("shut/in", O_RDONLY));
    printf("\n write:");
    SAY("theirs", opened("theirs", O_WRONLY));
    SAY("shown", opened("shown", O_RDWR));
    SAY("mine", opened("mine", O_WRONLY));
    SAY("closed", opened("closed", O_WRONLY));
    SAY("truncate shown", truncate("shown", 8));
    printf("\n access:");
    SAY("theirs", access("theirs", R_OK));
    SAY("closed w", access("closed", W_OK));
    SAY("shut x", access("shut", X_OK));
    SAY("shut w", access("shut", W_OK));
    printf("\n names:");
    SAY("stat shut/in", stat("shut/in", &s));
    SAY("create shut/new", opened("shut/new", O_CREAT | O_WRONLY));
    unlink("shut/new");
    SAY("mkdir theirs", mkdir("folder/new", 0755));
    rmdir("folder/new");
    SAY("mkdir mine", mkdir("new", 0755));
    printf(" of %d", stat("new", &s) ? -1 : (int)s.st_uid);
    SAY("make", opened("new/file", O_CREAT | O_WRONLY));
    printf(" of group %d", stat("new/file", &s) ? -1 : (int)s.st_gid);
    unlink("new/file");
    rmdir("new");
    SAY("unlink sticky", unlink("sticky/kept"));
    SAY("exec", run("runs"));
    printf("\n change:");
    SAY("mode", chmod("shown", 0644));
    SAY("owner", chown("shown", 1000, 1000));
    SAY("own mode", chmod("mine", 0600));
    printf("\n");
    fflush(stdout);
}

static void with(const char *name, unsigned drop, unsigned add) {
    make("sticky/kept", 0666, 1000);
    if (fork() == 0) {
        struct __user_cap_header_struct h = {_LINUX_CAPABILITY_VERSION_3, 0};
        struct __user_cap_data_struct d[2];
        syscall(SYS_capget, &h, d);
        d[0].effective = (d[0].effective & ~drop) | add;
        if (syscall(SYS_capset, &h, d))
            perror("capset");
        look(name);
        _exit(0);
    }
    wait(0);
    unlink("sticky/kept");
}

int main(int argc, char **argv) {
    umask(0);
    if (argc == 3) {
        if (chdir(argv[1]))
            return perror("base"), 2;
        look("there");
        return 0;
    }
    if (argc < 2 || mkdir(argv[1], 0755) || chdir(argv[1]))
        return perror("base"), 2;
    mkdir("shut", 0700);
    mkdir("folder", 0755);
    mkdir("sticky", 0777);
    chmod("sticky", 01777);
    make("theirs", 0600, 1000);
    make("shown", 0644, 1000);
    make("runs", 0700, 1000);
    make("mine", 0600, 0);
    make("closed", 0000, 0);
    make("shut/in", 0644, 1000);
    chown("shut", 1000, 1000);
    chown("folder", 1000, 1000);
    chown("sticky", 1000, 1000);
    with("all", SEARCH, 0);
    with("no DAC_OVERRIDE", OVERRIDE | SEARCH, 0);
    with("DAC_READ_SEARCH", OVERRIDE, SEARCH);
    with("none", ~0u, 0);
    make("sticky/kept", 0666, 1000);
    return 0;
}
