/* /proc/<pid>/root and /proc/<pid>/cwd as names on the way to a file, of the caller itself and of
 * another process of the container.
 * procroot DIR: a directory it may write in.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;

/* The file reached by `path` holds `want`. */
static void holds(const char *path, const char *want) {
    char buf[64] = {0};
    int f = open(path, O_RDONLY);
    if (f < 0 || read(f, buf, sizeof buf - 1) < 0 || strcmp(buf, want)) {
        printf("%s: %s \"%s\", not \"%s\"\n", path, f < 0 ? strerror(errno) : "holds", buf, want);
        bad = 1;
    }
    if (f >= 0)
        close(f);
}

static void same(const char *path, const char *as) {
    struct stat a, b;
    if (stat(path, &a) || stat(as, &b) || a.st_ino != b.st_ino || a.st_dev != b.st_dev) {
        printf("%s: not the file %s is\n", path, as);
        bad = 1;
    }
}

static void points_to(const char *link, const char *want) {
    char buf[PATH_MAX] = {0};
    if (readlink(link, buf, sizeof buf - 1) < 0 || strcmp(buf, want)) {
        printf("%s: reads \"%s\" (%s), not \"%s\"\n", link, buf, strerror(errno), want);
        bad = 1;
    }
}

static void write_file(const char *path, const char *text) {
    int f = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (f < 0 || write(f, text, strlen(text)) < 0) {
        perror(path);
        bad = 1;
    }
    close(f);
}

/* Everything reached through /proc/`who`, which works in DIR/`sub`. */
static void through(const char *who, const char *dir, const char *sub) {
    char p[PATH_MAX], q[PATH_MAX];
    snprintf(p, sizeof p, "/proc/%s/root%s/file", who, dir);
    holds(p, "top");
    snprintf(p, sizeof p, "/proc/%s/cwd/file", who);
    holds(p, sub);
    snprintf(p, sizeof p, "/proc/%s/cwd/../file", who);
    holds(p, "top");
    snprintf(q, sizeof q, "%s/%s", dir, sub);
    snprintf(p, sizeof p, "/proc/%s/cwd", who);
    points_to(p, q);
    same(p, q);
    snprintf(p, sizeof p, "/proc/%s/root", who);
    points_to(p, "/");
    same(p, "/");
    /* A write, and a new name, through them. */
    snprintf(p, sizeof p, "/proc/%s/root%s/new", who, dir);
    write_file(p, "new");
    snprintf(q, sizeof q, "%s/new", dir);
    holds(q, "new");
    if (unlink(p)) {
        perror(p);
        bad = 1;
    }
    snprintf(p, sizeof p, "/proc/%s/root%s/file/x", who, dir);
    struct stat s;
    if (stat(p, &s) != -1 || errno != ENOTDIR) {
        printf("%s: not ENOTDIR\n", p);
        bad = 1;
    }
}

int main(int c, char **v) {
    /* Run again by the child: says so and waits, in the directory it was left in. */
    if (c == 4) {
        char x = 'r';
        write(atoi(v[2]), &x, 1);
        read(atoi(v[3]), &x, 1);
        return 0;
    }
    if (c != 2)
        return 2;
    const char *dir = v[1];
    char p[PATH_MAX], who[32];
    snprintf(p, sizeof p, "%s/file", dir);
    write_file(p, "top");
    const char *subs[] = {"mine", "theirs"};
    for (int i = 0; i < 2; i++) {
        snprintf(p, sizeof p, "%s/%s", dir, subs[i]);
        mkdir(p, 0755);
        snprintf(p, sizeof p, "%s/%s/file", dir, subs[i]);
        write_file(p, subs[i]);
    }
    snprintf(p, sizeof p, "%s/mine", dir);
    if (chdir(p)) {
        perror(p);
        return 1;
    }
    through("self", dir, "mine");
    snprintf(who, sizeof who, "%d", getpid());
    through(who, dir, "mine");

    /* Another process, which changes directory after it started. */
    int ready[2], done[2];
    if (pipe(ready) || pipe(done))
        return 1;
    pid_t child = fork();
    if (child == 0) {
        close(done[1]);
        snprintf(p, sizeof p, "%s/theirs", dir);
        char x = chdir(p) ? 'e' : 'r';
        write(ready[1], &x, 1);
        read(done[0], &x, 1);
        _exit(0);
    }
    char x = 0;
    read(ready[0], &x, 1);
    snprintf(who, sizeof who, "%d", child);
    through(who, dir, "theirs");
    close(done[1]);
    waitpid(child, 0, 0);

    /* One that execs after it changed directory. */
    if (pipe(ready) || pipe(done))
        return 1;
    child = fork();
    if (child == 0) {
        close(done[1]);
        snprintf(p, sizeof p, "%s/theirs", dir);
        if (chdir(p))
            _exit(1);
        char out[16], in[16];
        snprintf(out, sizeof out, "%d", ready[1]);
        snprintf(in, sizeof in, "%d", done[0]);
        execl("/proc/self/exe", "procroot", "wait", out, in, (char *)0);
        _exit(1);
    }
    close(ready[1]);
    if (read(ready[0], &x, 1) != 1) {
        puts("the second child did not start");
        return 1;
    }
    snprintf(who, sizeof who, "%d", child);
    through(who, dir, "theirs");
    close(done[1]);
    waitpid(child, 0, 0);
    puts(bad ? "procroot failed" : "procroot ok");
    return bad;
}
