/* A descriptor of a directory is of the directory, not of the name it was opened by, and so is
 * the current directory; the same holds for an O_PATH descriptor of a link or a FIFO.
 * dirfollow DIR: a directory it may write in.
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
#define OK(x)                                                                  \
    do {                                                                       \
        if (!(x)) {                                                            \
            printf("line %d: %s (errno %d)\n", __LINE__, #x, errno);           \
            bad = 1;                                                           \
        }                                                                      \
    } while (0)

static void make(int at, const char *name) {
    int fd = openat(at, name, O_WRONLY | O_CREAT | O_EXCL, 0644);
    OK(fd >= 0);
    close(fd);
}

static int there(const char *name) {
    struct stat s;
    return lstat(name, &s) == 0;
}

/* Whether what /proc says `fd` holds (or the path itself) ends in `tail`. */
static int ends(const char *path, const char *tail) {
    char b[512];
    ssize_t n = readlink(path, b, sizeof b - 1);
    if (n < 0)
        return 0;
    b[n] = 0;
    size_t t = strlen(tail);
    return (size_t)n >= t && !strcmp(b + n - t, tail);
}

static int fd_ends(int fd, const char *tail) {
    char path[40];
    snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
    return ends(path, tail);
}

static int cwd_ends(const char *tail) {
    char b[512];
    size_t t = strlen(tail), n;
    if (!getcwd(b, sizeof b))
        return 0;
    n = strlen(b);
    return n >= t && !strcmp(b + n - t, tail);
}

static int lists(int fd, const char *name) {
    char b[1024];
    int found = 0;
    lseek(fd, 0, SEEK_SET);
    for (;;) {
        long n = syscall(SYS_getdents64, fd, b, sizeof b);
        if (n <= 0)
            return found;
        for (long at = 0; at < n;) {
            struct dirent *d = (struct dirent *)(b + at);
            found |= !strcmp(d->d_name, name);
            at += d->d_reclen;
        }
    }
}

/* Gives "d" another name (or its parent "p" one), in this process or in a child. */
static void moved(const char *from, const char *to, int by_child) {
    pid_t child = by_child ? fork() : 0;
    if (child == 0) {
        OK(rename(from, to) == 0);
        if (by_child)
            _exit(bad);
    } else {
        int status = -1;
        OK(child > 0 && waitpid(child, &status, 0) == child && status == 0);
    }
}

static void follow(int by_child, int of_parent) {
    OK(mkdir("p", 0755) == 0 && mkdir("p/d", 0755) == 0);
    make(AT_FDCWD, "p/d/f");
    int fd = open("p/d", O_RDONLY | O_DIRECTORY);
    int path = open("p/d", O_PATH);
    int here = open(".", O_RDONLY | O_DIRECTORY);
    OK(fd >= 0 && path >= 0 && here >= 0 && chdir("p/d") == 0);
    struct stat before, s;
    OK(fstat(fd, &before) == 0);
    OK(fchdir(here) == 0);
    OK(fchdir(fd) == 0);

    const char *now = of_parent ? "q/d" : "p/e";
    char top[64], name[64];
    OK(fchdir(here) == 0);
    OK(chdir("p/d") == 0);
    snprintf(top, sizeof top, "../../%s", of_parent ? "p" : "p/d");
    snprintf(name, sizeof name, "../../%s", of_parent ? "q" : "p/e");
    moved(top, name, by_child);
    /* The old names are taken by others, which must be left alone. */
    OK(fchdir(here) == 0);
    if (of_parent)
        OK(mkdir("p", 0755) == 0);
    OK(mkdir("p/d", 0755) == 0);
    OK(fchdir(fd) == 0);

    char tail[64];
    snprintf(tail, sizeof tail, "/%s", now);
    OK(cwd_ends(tail));
    OK(ends("/proc/self/cwd", tail));
    OK(fd_ends(fd, tail));
    OK(fd_ends(path, tail));
    OK(fstat(fd, &s) == 0 && s.st_ino == before.st_ino);
    OK(fstatat(path, "f", &s, 0) == 0);
    OK(fstatat(fd, "f", &s, 0) == 0);
    OK(there("f"));
    make(fd, "g");
    OK(mkdirat(path, "h", 0755) == 0);
    OK(lists(fd, "f"));
    OK(unlinkat(fd, "g", 0) == 0);
    OK(unlinkat(path, "h", AT_REMOVEDIR) == 0);
    make(AT_FDCWD, "k");
    OK(fchmod(fd, 0700) == 0);

    OK(fchdir(here) == 0);
    char full[96];
    snprintf(full, sizeof full, "%s/k", now);
    OK(there(full));
    OK(!there("p/d/f") && !there("p/d/g") && !there("p/d/h") && !there("p/d/k"));
    OK(stat(now, &s) == 0 && (s.st_mode & 07777) == 0700);
    OK(stat("p/d", &s) == 0 && (s.st_mode & 07777) == 0755);

    close(fd);
    close(path);
    close(here);
    snprintf(full, sizeof full, "%s/f", now);
    OK(unlink(full) == 0);
    snprintf(full, sizeof full, "%s/k", now);
    OK(unlink(full) == 0);
    OK(rmdir(now) == 0 && rmdir("p/d") == 0 && rmdir("p") == 0);
    if (of_parent)
        OK(rmdir("q") == 0);
}

static void removed(void) {
    OK(mkdir("d", 0755) == 0);
    int here = open(".", O_RDONLY | O_DIRECTORY);
    int fd = open("d", O_RDONLY | O_DIRECTORY);
    OK(fd >= 0 && chdir("d") == 0);
    OK(rmdir("../d") == 0);
    OK(fchdir(here) == 0 && mkdir("d", 0755) == 0);
    struct stat s;
    OK(fstat(fd, &s) == 0 && S_ISDIR(s.st_mode) && s.st_nlink == 0);
    OK(openat(fd, "x", O_WRONLY | O_CREAT, 0644) == -1 && errno == ENOENT);
    OK(mkdirat(fd, "x", 0755) == -1 && errno == ENOENT);
    char b[512];
    OK(syscall(SYS_getdents64, fd, b, sizeof b) == -1 && errno == ENOENT);
    OK(fd_ends(fd, "/d (deleted)"));
    OK(!there("d/x"));
    close(fd);
    close(here);
    OK(rmdir("d") == 0);
}

/* O_PATH of what has nothing to open. */
static void others(int by_child) {
    OK(symlink("target", "l") == 0 && mkfifo("fifo", 0600) == 0);
    int l = open("l", O_PATH | O_NOFOLLOW);
    int f = open("fifo", O_PATH);
    OK(l >= 0 && f >= 0);
    moved("l", "l2", by_child);
    moved("fifo", "fifo2", by_child);
    make(AT_FDCWD, "l");
    make(AT_FDCWD, "fifo");
    struct stat s;
    char b[16] = {0};
    OK(fstat(l, &s) == 0 && S_ISLNK(s.st_mode));
    OK(readlinkat(l, "", b, sizeof b - 1) == 6 && !strcmp(b, "target"));
    OK(fstat(f, &s) == 0 && S_ISFIFO(s.st_mode));
    OK(fd_ends(l, "/l2") && fd_ends(f, "/fifo2"));
    close(l);
    close(f);
    OK(unlink("l") == 0 && unlink("l2") == 0 && unlink("fifo") == 0 && unlink("fifo2") == 0);
}

int main(int c, char **v) {
    if (c != 2 || chdir(v[1]))
        return 2;
    umask(0);
    for (int by_child = 0; by_child < 2; by_child++) {
        for (int of_parent = 0; of_parent < 2; of_parent++) {
            int before = bad;
            bad = 0;
            follow(by_child, of_parent);
            if (bad)
                printf("in: by a child %d, parent renamed %d\n", by_child, of_parent);
            bad |= before;
        }
        others(by_child);
    }
    removed();
    puts(bad ? "dirfollow failed" : "dirfollow ok");
    return bad;
}
