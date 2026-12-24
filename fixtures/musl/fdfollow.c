/* A descriptor is of its file, not of the name it was opened by: what goes through it (fchmod,
 * the /proc link, AT_EMPTY_PATH) reaches that file after the name was given to another one.
 * fdfollow DIR: a directory it may write in.
 */
#define _GNU_SOURCE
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

static void make(const char *name, const char *text) {
    int fd = open(name, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    OK(fd >= 0 && write(fd, text, strlen(text)) == (ssize_t)strlen(text));
    close(fd);
}

static int holds(const char *name, const char *text) {
    char b[16] = {0};
    int fd = open(name, O_RDONLY);
    if (fd < 0)
        return 0;
    ssize_t n = read(fd, b, sizeof b - 1);
    close(fd);
    return n == (ssize_t)strlen(text) && !strcmp(b, text);
}

static int mode_of(const char *name) {
    struct stat s;
    return stat(name, &s) ? -1 : (int)(s.st_mode & 07777);
}

static int link_fd(int fd, const char *to) {
    return linkat(fd, "", AT_FDCWD, to, AT_EMPTY_PATH);
}

static int link_proc(int fd, const char *to) {
    char path[40];
    snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
    return linkat(AT_FDCWD, path, AT_FDCWD, to, AT_SYMLINK_FOLLOW);
}

/* The name of the descriptor's file is taken by another; with `moved`, the file keeps one. */
static void follow(int flags, int moved, int by_child) {
    make("a", "old");
    make("other", "new");
    int fd = open("a", flags);
    OK(fd >= 0);
    pid_t child = by_child ? fork() : 0;
    if (child == 0) {
        if (moved)
            OK(rename("a", "b") == 0);
        OK(rename("other", "a") == 0);
        if (by_child)
            _exit(bad);
    } else {
        int status = -1;
        OK(child > 0 && waitpid(child, &status, 0) == child && status == 0);
    }

    if (flags != O_PATH) {
        OK(fchmod(fd, 0600) == 0);
        OK(fchown(fd, 0, 0) == 0);
    }
    OK(syscall(SYS_fchmodat2, fd, "", 0640, AT_EMPTY_PATH) == 0);
    char path[40];
    snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
    OK(chmod(path, 0604) == 0);
    struct stat s;
    OK(fstat(fd, &s) == 0 && (s.st_mode & 07777) == 0604);
    // The file that took the name is left alone.
    OK(mode_of("a") == 0644 && holds("a", "new"));

    if (moved) {
        OK(mode_of("b") == 0604);
        OK(link_fd(fd, "c") == 0 && holds("c", "old"));
        OK(link_proc(fd, "d") == 0 && holds("d", "old"));
        OK(unlink("b") == 0 && unlink("c") == 0 && unlink("d") == 0);
    } else {
        // No name left: Linux gives it none again.
        OK(link_fd(fd, "c") == -1 && errno == ENOENT);
        OK(link_proc(fd, "d") == -1 && errno == ENOENT);
    }
    close(fd);
    OK(unlink("a") == 0);
}

int main(int c, char **v) {
    if (c != 2 || chdir(v[1]))
        return 2;
    umask(0);
    const int flags[] = {O_RDONLY, O_RDWR, O_PATH};
    for (int by_child = 0; by_child < 2; by_child++)
        for (int moved = 0; moved < 2; moved++)
            for (int i = 0; i < 3; i++) {
                int before = bad;
                bad = 0;
                follow(flags[i], moved, by_child);
                if (bad)
                    printf("in: flags %#x moved %d by a child %d\n", flags[i], moved, by_child);
                bad |= before;
                unlink("a"), unlink("b"), unlink("c"), unlink("d"), unlink("other");
            }
    puts(bad ? "fdfollow failed" : "fdfollow ok");
    return bad;
}
