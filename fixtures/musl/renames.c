// What Linux does with names and Windows has no single call for, on the filesystem of a folder:
// O_TMPFILE, RENAME_EXCHANGE, a directory renamed over an empty one, and a directory renamed while
// something in it is open. Prints one line for each group; the numbers are what Linux gives.
// Usage: renames FOLDER [OTHER MOUNT]
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

enum { NOREPLACE = 1, EXCHANGE = 2 };

// 0 or the errno.
static int e(int r) { return r < 0 ? errno : 0; }
static int swap(const char *a, const char *b) {
    return e(syscall(SYS_renameat2, AT_FDCWD, a, AT_FDCWD, b, EXCHANGE));
}
static void put(const char *path, const char *text) {
    int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    write(fd, text, strlen(text));
    close(fd);
}
static const char *get(const char *path) {
    static char all[4][32];
    static int k;
    char *to = all[k++ % 4];
    int fd = open(path, O_RDONLY);
    if (fd < 0) return "-";
    int n = read(fd, to, 31);
    to[n < 0 ? 0 : n] = 0;
    close(fd);
    return to;
}
static int names(const char *dir) {
    int n = 0;
    DIR *d = opendir(dir);
    for (struct dirent *x; d && (x = readdir(d));) n += strcmp(x->d_name, ".") && strcmp(x->d_name, "..");
    if (d) closedir(d);
    return n;
}
static int name_it(int fd, const char *to, int how) {
    char self[40];
    snprintf(self, sizeof self, "/proc/self/fd/%d", fd);
    return e(how ? linkat(AT_FDCWD, self, AT_FDCWD, to, AT_SYMLINK_FOLLOW)
                 : linkat(fd, "", AT_FDCWD, to, AT_EMPTY_PATH));
}

static void unnamed(const char *other) {
    struct stat st = {0}, at = {0};
    char b[16] = {0};
    mkdir("t", 0755);
    umask(022);
    int fd = open("t", O_TMPFILE | O_RDWR, 0666);
    printf("tmpfile %d", fd >= 0 ? 0 : errno);
    write(fd, "hello", 5);
    fstat(fd, &st);
    printf(" nlink %d mode %o size %d in-folder %d here %d", (int)st.st_nlink, st.st_mode & 07777,
           (int)st.st_size, names("t"), names("."));
    printf(" rdonly %d excl", e(open("t", O_TMPFILE | O_RDONLY, 0600)));
    int x = open("t", O_TMPFILE | O_WRONLY | O_EXCL, 0600);
    printf(" %d %d file %d missing %d\n", name_it(x, "t/x", 1), name_it(x, "t/x", 0),
           e(open("self", O_TMPFILE | O_RDWR, 0600)), e(open("none", O_TMPFILE | O_RDWR, 0600)));
    close(x);

    put("t/taken", "taken");
    printf("named taken %d", name_it(fd, "t/taken", 1));
    // By a child: the file is the same one there.
    fflush(stdout);
    if (fork() == 0) _exit(name_it(fd, "t/named", 1) || name_it(fd, "t/named", 1) != EEXIST);
    int status;
    wait(&status);
    fstat(fd, &st);
    stat("t/named", &at);
    printf(" child %d nlink %d same %d text %s", status, (int)st.st_nlink, st.st_ino == at.st_ino,
           get("t/named"));
    printf(" again %d nlink", name_it(fd, "t/second", 0));
    stat("t/named", &at);
    printf(" %d", (int)at.st_nlink);
    write(fd, " more", 5);
    fchmod(fd, 0600);
    close(fd);
    stat("t/second", &at);
    printf(" after %s mode %o here %d", get("t/second"), at.st_mode & 07777, names("."));
    // The name it was linked by goes, the file and its other name do not.
    fd = open("t/named", O_RDONLY);
    unlink("t/named");
    pread(fd, b, 5, 0);
    printf(" third %d %s", name_it(fd, "t/third", 1), b);
    close(fd);
    if (other) {
        char far[200];
        snprintf(far, sizeof far, "%s/far", other);
        fd = open("t", O_TMPFILE | O_RDWR, 0600);
        printf(" far %d", name_it(fd, far, 1));
        close(fd);
    }
    puts("");
}

static void traded(const char *other) {
    struct stat a, b, n;
    mkdir("x", 0755), mkdir("y", 0755), mkdir("y/in", 0755);
    put("a", "a"), put("y/b", "b"), put("x/one", "1"), put("y/in/two", "2");
    chmod("a", 0600);
    symlink("a", "l");
    stat("a", &a), stat("y/b", &b);
    int fd = open("a", O_RDWR);
    printf("exchange %d %s %s", swap("a", "y/b"), get("a"), get("y/b"));
    stat("y/b", &n);
    printf(" ino %d mode %o", n.st_ino == a.st_ino, n.st_mode & 07777);
    stat("a", &n);
    printf(" ino %d nlink %d", n.st_ino == b.st_ino, (int)n.st_nlink);
    // What was open follows its file, which can have a further name.
    write(fd, "A", 1);
    printf(" open %s name %d %s", get("y/b"), name_it(fd, "y/c", 1), get("y/c"));
    close(fd);
    unlink("y/c");
    char to[16] = {0};
    printf(" link %d", swap("l", "a"));
    readlink("a", to, sizeof to - 1);
    printf(" %s %s back %d\n", to, get("l"), swap("a", "l"));

    fd = open("x/one", O_RDONLY);
    int d = open("x", O_RDONLY | O_DIRECTORY);
    printf("folders %d %s %s", swap("x", "y"), get("y/one"), get("x/in/two"));
    printf(" by-fd %d text %s", faccessat(d, "one", F_OK, 0), read(fd, to, 1) == 1 ? "1" : "-");
    printf(" file %d %s %s", swap("a", "y"), get("y"), get("a/one"));
    printf(" back %d here %d", swap("y", "a"), names("."));
    close(d), close(fd);
    printf(" same %d missing %d inside %d %d", swap("a", "a"), swap("a", "none"), swap("x", "x/in"),
           swap("x/in", "x"));
    if (other) {
        char far[200];
        snprintf(far, sizeof far, "%s/far", other);
        put(far, "far");
        printf(" far %d %d %d", swap("a", far), e(rename("a", far)), e(link("a", far)));
        snprintf(far, sizeof far, "%s/new", other);
        printf(" %d", e(link("a", far)));
    }
    puts("");
}

static void folders(void) {
    struct stat st;
    mkdir("d", 0755), mkdir("d/sub", 0755), mkdir("empty", 0755), mkdir("full", 0755);
    put("d/f", "f"), put("d/sub/g", "g"), put("full/x", "");
    int in = open("full", O_RDONLY | O_DIRECTORY);
    printf("over full %d noreplace %d file %d empty %d", e(rename("d", "full")),
           e(syscall(SYS_renameat2, AT_FDCWD, "d", AT_FDCWD, "empty", NOREPLACE)),
           e(rename("d", "full/x")), e(rename("d", "empty")));
    close(in);
    int f = open("empty/f", O_RDWR), g = open("empty/sub/g", O_RDONLY);
    int sub = open("empty/sub", O_RDONLY | O_DIRECTORY);
    // Another process has one of them open too, and is in the directory.
    int go[2], ready[2];
    pipe(go), pipe(ready);
    fflush(stdout);
    if (fork() == 0) {
        char c = 0;
        chdir("empty/sub");
        int h = open("g", O_RDONLY);
        write(ready[1], &c, 1);
        read(go[0], &c, 1);
        struct stat a, b;
        _exit(fstat(h, &a) || stat("../sub/g", &b) || a.st_ino != b.st_ino);
    }
    char c;
    read(ready[0], &c, 1);
    printf("\nin use %d %s %s", e(rename("empty", "moved")), get("moved/f"), get("moved/sub/g"));
    write(go[1], &c, 1);
    int status;
    wait(&status);
    write(f, "F", 1);
    fstat(f, &st);
    printf(" child %d open %s nlink %d by-fd %d gone %d", status, get("moved/f"), (int)st.st_nlink,
           faccessat(sub, "g", F_OK, 0), e(access("empty", F_OK)));
    mkdir("again", 0755);
    printf(" over empty %d %s", e(rename("moved", "again")), get("again/f"));
    // Mapped, and written through the mapping.
    char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
    printf(" mapped %d", e(rename("again", "last")));
    m[0] = 'M';
    msync(m, 4096, MS_SYNC);
    munmap(m, 4096);
    unlink("last/sub/g");
    printf(" %s removed %d", get("last/f"), e(rename("last", "end")));
    close(f), close(g), close(sub);
    printf(" here %d\n", names("."));
}

// Who watches the folder above hears of nothing but what was done in it.
static void heard(int watch) {
    char buf[4096] __attribute__((aligned(8)));
    int others = 0, last = 0;
    put("../last", "");
    unlink("../last");
    struct pollfd p = {watch, POLLIN, 0};
    while (poll(&p, 1, 300) > 0) {
        int n = read(watch, buf, sizeof buf);
        for (char *at = buf; at < buf + n;) {
            struct inotify_event *e = (void *)at;
            if (e->len && !strcmp(e->name, "last")) last |= e->mask & (IN_CREATE | IN_DELETE);
            else if (e->len && strcmp(e->name, "work")) others++, printf("%s ", e->name);
            at += sizeof *e + e->len;
        }
    }
    printf("heard last %x others %d\n", last, others);
}

int main(int n, char **v) {
    const char *other = n > 2 ? v[2] : 0;
    if (chdir(v[1])) return perror(v[1]), 1;
    mkdir("work", 0755);
    if (chdir("work")) return 1;
    int watch = inotify_init1(IN_CLOEXEC);
    inotify_add_watch(watch, "..", IN_ALL_EVENTS);
    put("self", "");
    unnamed(other);
    traded(other);
    folders();
    heard(watch);
    return 0;
}
