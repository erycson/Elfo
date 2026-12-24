// The defaults of fs.protected_{hardlinks,symlinks,fifos,regular}, in the folder argv[1].
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int failed;

#define OK(x) check((x) >= 0, __LINE__, #x)
#define ERR(e, x) check((errno = 0, (x) < 0) && errno == (e), __LINE__, #x)

static void check(int ok, int line, const char *what) {
    if (!ok) {
        printf("line %d: %s (errno %d)\n", line, what, errno);
        failed = 1;
    }
}

static int reads(const char *path, const char *value) {
    char buf[16] = {0};
    int fd = open(path, O_RDONLY);
    if (fd < 0)
        return -1;
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    return n > 0 && !strcmp(buf, value) ? 0 : -1;
}

static int opened(const char *path, int flags) {
    int fd = open(path, flags, 0666);
    if (fd >= 0)
        close(fd);
    return fd;
}

static void file(const char *path, mode_t mode) {
    OK(opened(path, O_CREAT | O_WRONLY));
    OK(chmod(path, mode));
}

static void as(uid_t user, void (*what)(void)) {
    fflush(stdout);
    pid_t child = fork();
    if (child == 0) {
        OK(setgid(user));
        OK(setuid(user));
        what();
        fflush(stdout);
        _exit(failed);
    }
    int status;
    OK(waitpid(child, &status, 0));
    failed |= !WIFEXITED(status) || WEXITSTATUS(status);
}

static void links(void) {
    struct stat s;
    ERR(EPERM, link("of_root", "own/a"));
    ERR(EPERM, link("suid", "own/b"));
    ERR(EPERM, link("sgid_run", "own/c"));
    ERR(EPERM, link("fifo", "own/d"));
    ERR(EPERM, link("link_of_root", "own/e"));
    ERR(EEXIST, link("of_root", "own/taken"));
    OK(link("anyone", "own/f"));
    OK(link("sgid", "own/g"));
    OK(link("own/taken", "own/h"));
    // Symbolic links and files left in the sticky folders, by the user that the others meet.
    OK(symlink("../of_root", "sticky/mine"));
    OK(symlink("..", "sticky/folder"));
    OK(stat("sticky/mine", &s));
    OK(opened("sticky/file", O_CREAT | O_WRONLY));
    OK(chmod("sticky/file", 0666));
    OK(opened("group/file", O_CREAT | O_WRONLY));
    OK(chmod("group/file", 0666));
    OK(mkfifo("sticky/fifo", 0666));
    OK(chmod("sticky/fifo", 0666));
    OK(mkfifo("group/fifo", 0666));
    OK(chmod("group/fifo", 0666));
    OK(opened("sticky/file", O_CREAT | O_WRONLY));
    OK(opened("sticky/of_root", O_CREAT | O_RDONLY));
}

static void another(void) {
    struct stat s;
    ERR(EACCES, stat("sticky/mine", &s));
    ERR(EACCES, opened("sticky/mine", O_RDONLY));
    OK(lstat("sticky/mine", &s));
    ERR(EACCES, opened("sticky/file", O_CREAT | O_WRONLY));
    OK(opened("sticky/file", O_WRONLY));
}

int main(int argc, char **argv) {
    struct stat s;
    char buf[64];
    if (argc < 2 || chdir(argv[1]))
        return 2;
    umask(0);
    OK(reads("/proc/sys/fs/protected_hardlinks", "1\n"));
    OK(reads("/proc/sys/fs/protected_symlinks", "1\n"));
    OK(reads("/proc/sys/fs/protected_fifos", "1\n"));
    OK(reads("/proc/sys/fs/protected_regular", "2\n"));
    file("of_root", 0644);
    file("anyone", 0666);
    file("suid", 04666);
    file("sgid_run", 02676);
    file("sgid", 02666);
    OK(mkfifo("fifo", 0666));
    OK(symlink("of_root", "link_of_root"));
    OK(mkdir("own", 0755));
    file("own/taken", 0444);
    OK(chown("own", 1000, 1000));
    OK(chown("own/taken", 1000, 1000));
    OK(mkdir("sticky", 01777));
    OK(mkdir("group", 01775));
    OK(chown("group", 0, 1000));
    file("sticky/of_root", 0644);
    as(1000, links);
    // Root is one more user to these rules.
    ERR(EACCES, stat("sticky/mine", &s));
    ERR(EACCES, opened("sticky/mine", O_RDONLY));
    OK(lstat("sticky/mine", &s));
    OK(readlink("sticky/mine", buf, sizeof buf));
    // A link on the way is not the last one.
    OK(stat("sticky/folder/of_root", &s));
    ERR(EACCES, opened("sticky/file", O_CREAT | O_WRONLY));
    ERR(EEXIST, opened("sticky/file", O_CREAT | O_EXCL | O_WRONLY));
    OK(opened("sticky/file", O_WRONLY));
    ERR(EACCES, opened("sticky/fifo", O_CREAT | O_RDWR));
    OK(opened("sticky/fifo", O_RDWR));
    ERR(EACCES, opened("group/file", O_CREAT | O_WRONLY));
    OK(opened("group/fifo", O_CREAT | O_RDWR));
    OK(link("of_root", "own/i"));
    as(1001, another);
    puts(failed ? "protected failed" : "protected ok");
    return failed;
}
