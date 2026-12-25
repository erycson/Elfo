/* ".." leaves the directory the name before it led to, and what is no directory cannot be left;
 * a directory opens and lists as one.
 * wayup DIR: a directory it may write in.
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int bad;
#define OK(x)                                                                  \
    do {                                                                       \
        if (!(x)) {                                                            \
            printf("line %d: %s (errno %d)\n", __LINE__, #x, errno);           \
            bad = 1;                                                           \
        }                                                                      \
    } while (0)

static void make(const char *name) {
    int fd = open(name, O_WRONLY | O_CREAT | O_EXCL, 0644);
    OK(fd >= 0);
    OK(write(fd, name, strlen(name)) == (ssize_t)strlen(name));
    close(fd);
}

/* Whether `name` is the file made as `made`. */
static int is(const char *name, const char *made) {
    char b[128] = {0};
    int fd = open(name, O_RDONLY);
    if (fd < 0)
        return 0;
    ssize_t n = read(fd, b, sizeof b - 1);
    close(fd);
    struct stat s, t;
    return n == (ssize_t)strlen(made) && !strcmp(b, made) && !stat(name, &s) &&
           !lstat(made, &t) && s.st_ino == t.st_ino;
}

static int fails(const char *name, int flags, int with) {
    errno = 0;
    int fd = open(name, flags, 0644);
    if (fd >= 0)
        close(fd);
    return fd < 0 && errno == with;
}

static int stat_fails(const char *name, int with) {
    struct stat s;
    errno = 0;
    return stat(name, &s) < 0 && errno == with;
}

int main(int argc, char **argv) {
    if (argc != 2 || chdir(argv[1]))
        return 2;
    OK(!mkdir("a", 0755) && !mkdir("a/b", 0755) && !mkdir("a/b/c", 0755));
    OK(!mkdir("x", 0755) && !mkdir("x/y", 0755) && !mkdir("x/y/z", 0755));
    make("top");
    make("a/top");
    make("x/top");
    make("x/y/top");

    /* No links on the way. */
    OK(is("a/../top", "top"));
    OK(is("a/b/../top", "a/top"));
    OK(is("a/b/c/../../top", "a/top"));
    OK(is("a/b/c/../../../x/y/z/../top", "x/y/top"));
    OK(is("a/./b//../top", "a/top"));
    char path[512];
    snprintf(path, sizeof path, "%s/a/b/c/../../../x/top", argv[1]);
    OK(is(path, "x/top"));
    OK(is("a/b/c/../../../../../../../../../proc/self/cwd/top", "top"));

    /* A link to a directory is left by where it leads. */
    OK(!symlink("../x/y", "a/link"));
    OK(is("a/link/../top", "x/top"));
    OK(is("a/link/z/../top", "x/y/top"));
    OK(is("a/b/../link/z/../../top", "x/top"));
    snprintf(path, sizeof path, "%s/a/link/../top", argv[1]);
    OK(is(path, "x/top"));
    snprintf(path, sizeof path, "%s/x/y", argv[1]);
    OK(!symlink(path, "a/whole"));
    OK(is("a/whole/../top", "x/top"));
    /* One at the end, after a "..". */
    OK(!symlink("y/top", "x/last"));
    OK(is("a/../x/last", "x/y/top"));
    OK(fails("a/../x/last", O_RDONLY | O_NOFOLLOW, ELOOP));

    /* What is not there, or no directory, is not left. */
    OK(fails("missing/../top", O_RDONLY, ENOENT));
    OK(fails("a/missing/../../top", O_RDONLY, ENOENT));
    OK(fails("top/../top", O_RDONLY, ENOTDIR));
    OK(fails("a/top/../../top", O_RDONLY, ENOTDIR));
    OK(stat_fails("missing/..", ENOENT));
    OK(stat_fails("top/..", ENOTDIR));
    OK(!symlink("nowhere", "a/broken"));
    OK(fails("a/broken/../top", O_RDONLY, ENOENT));

    /* Opening directories. */
    OK(fails("a", O_WRONLY, EISDIR));
    OK(fails("a", O_RDWR, EISDIR));
    OK(fails("a", O_RDONLY | O_CREAT, EISDIR));
    OK(fails("a", O_RDONLY | O_CREAT | O_EXCL, EEXIST));
    OK(fails("top", O_RDONLY | O_DIRECTORY, ENOTDIR));
    OK(fails("none", O_RDONLY | O_DIRECTORY, ENOENT));
    int fd = open("a/link", O_RDONLY | O_DIRECTORY);
    struct stat s, t;
    OK(fd >= 0 && !fstat(fd, &s) && !stat("x/y", &t) && s.st_ino == t.st_ino);
    char b;
    OK(read(fd, &b, 1) < 0 && errno == EISDIR);
    close(fd);

    /* What a listing says of each name. */
    DIR *d = opendir("a");
    OK(d != 0);
    int seen = 0;
    for (struct dirent *e; d && (e = readdir(d));) {
        if (e->d_name[0] == '.')
            continue;
        int kind = !strcmp(e->d_name, "b") ? DT_DIR : !strcmp(e->d_name, "top") ? DT_REG : DT_LNK;
        OK(e->d_type == kind);
        seen++;
    }
    OK(seen == 5);
    closedir(d);
    puts(bad ? "wayup failed" : "wayup ok");
    return bad;
}
