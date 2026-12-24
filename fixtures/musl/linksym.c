/* linkat() without AT_SYMLINK_FOLLOW of a symbolic link: a second name for the link itself.
 * linksym DIR: a directory it may write in.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int bad;

#define OK(x)                                                                                      \
    do {                                                                                           \
        if (!(x)) {                                                                                \
            printf("line %d: %s (%s)\n", __LINE__, #x, strerror(errno));                           \
            bad = 1;                                                                               \
        }                                                                                          \
    } while (0)

/* `name` is a symbolic link to `target` with `links` names. */
static int is_link(const char *name, const char *target, unsigned links) {
    struct stat s;
    char buf[PATH_MAX] = {0};
    if (lstat(name, &s) || !S_ISLNK(s.st_mode) || s.st_nlink != links)
        return 0;
    return readlink(name, buf, sizeof buf - 1) >= 0 && !strcmp(buf, target);
}

static void with(const char *target, const char *first, const char *second, const char *third) {
    struct stat a, b;
    OK(symlink(target, first) == 0);
    OK(link(first, second) == 0);
    OK(is_link(first, target, 2));
    OK(is_link(second, target, 2));
    OK(lstat(first, &a) == 0 && lstat(second, &b) == 0 && a.st_ino == b.st_ino);
    OK(link(first, second) == -1 && errno == EEXIST);
    /* The name can be moved and taken away like any other. */
    OK(rename(second, third) == 0);
    OK(is_link(third, target, 2));
    OK(unlink(first) == 0);
    OK(is_link(third, target, 1));
    OK(unlink(third) == 0);
}

int main(int c, char **v) {
    if (c != 2 || chdir(v[1]))
        return 2;
    int f = open("file", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    OK(f >= 0 && write(f, "data", 4) == 4 && close(f) == 0);
    OK(mkdir("dir", 0755) == 0);
    with("file", "to-file", "to-file-2", "to-file-3");
    with("dir", "to-dir", "to-dir-2", "to-dir-3");
    with("nowhere", "dangling", "dangling-2", "dangling-3");
    /* One name replaced by another file leaves the other with one. */
    OK(symlink("file", "kept") == 0 && link("kept", "replaced") == 0);
    OK(rename("file", "replaced") == 0);
    OK(is_link("kept", "file", 1));
    /* Following still names the file the link leads to. */
    OK(rename("replaced", "file") == 0);
    struct stat s;
    OK(linkat(AT_FDCWD, "kept", AT_FDCWD, "hard", AT_SYMLINK_FOLLOW) == 0);
    OK(lstat("hard", &s) == 0 && S_ISREG(s.st_mode) && s.st_nlink == 2);
    OK(unlink("hard") == 0 && unlink("kept") == 0 && unlink("file") == 0 && rmdir("dir") == 0);
    puts(bad ? "linksym failed" : "linksym ok");
    return bad;
}
