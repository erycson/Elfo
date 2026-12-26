// inotify: directory and file events, rename cookie, IGNORED, blocking and across processes.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int errors;
static void check(const char *name, int ok) {
    printf("%s %s", name, ok ? "ok" : "FAILED");
    if (!ok) printf(": %s", strerror(errno));
    printf("\n");
    fflush(stdout);
    errors += !ok;
}

struct ev { int wd; unsigned mask, cookie; char name[64]; };
static struct ev evs[64];

static int read_events(int ino) {
    char buf[4096] __attribute__((aligned(8)));
    int n = read(ino, buf, sizeof buf), k = 0;
    if (n <= 0) return n;
    for (char *p = buf; p < buf + n && k < 64;) {
        struct inotify_event *e = (void *)p;
        evs[k].wd = e->wd;
        evs[k].mask = e->mask;
        evs[k].cookie = e->cookie;
        snprintf(evs[k].name, sizeof evs[k].name, "%s", e->len ? e->name : "");
        k++;
        p += sizeof *e + e->len;
    }
    return k;
}

static int has(int k, unsigned mask, const char *name) {
    for (int i = 0; i < k; i++)
        if (evs[i].mask == mask && !strcmp(evs[i].name, name)) return 1;
    return 0;
}

static void write_file(const char *path, const char *t) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    write(fd, t, strlen(t));
    close(fd);
}

// `heir DIR`: a process watches DIR, forks and exits; its child goes on reading the events of
// what the host does there.
static int heir(const char *dir) {
    int done[2];
    if (pipe(done))
        return 1;
    pid_t a = fork();
    if (a == 0) {
        int ino = inotify_init1(0);
        // Watched before, and let go of for long enough to be forgotten.
        struct inotify_event last;
        if (inotify_rm_watch(ino, inotify_add_watch(ino, dir, IN_CREATE)) ||
            read(ino, &last, sizeof last) != sizeof last || last.mask != IN_IGNORED)
            _exit(2);
        usleep(300000);
        if (inotify_add_watch(ino, dir, IN_CREATE) < 0)
            _exit(1);
        if (fork() != 0)
            _exit(0);
        close(done[0]);
        for (;;) {
            char buf[4096] __attribute__((aligned(8)));
            int n = read(ino, buf, sizeof buf);
            if (n <= 0)
                _exit(1);
            for (char *p = buf; p < buf + n;) {
                struct inotify_event *ev = (void *)p;
                printf("heir %s\n", ev->name);
                fflush(stdout);
                if (!strcmp(ev->name, "end"))
                    _exit(0);
                p += sizeof *ev + ev->len;
            }
        }
    }
    close(done[1]);
    int status = 1;
    waitpid(a, &status, 0);
    printf("parent gone %d\n", status);
    fflush(stdout);
    char c;
    while (read(done[0], &c, 1) > 0) {
    }
    return status;
}

int main(int argc, char **argv) {
    if (argc > 2 && !strcmp(argv[1], "heir"))
        return heir(argv[2]);
    char dir[200], f[256], g[256], d[256];
    snprintf(dir, sizeof dir, "%s/w", argc > 1 ? argv[1] : "/tmp");
    mkdir(dir, 0755);
    snprintf(f, sizeof f, "%s/f", dir);
    snprintf(g, sizeof g, "%s/g", dir);
    snprintf(d, sizeof d, "%s/d", dir);

    int ino = inotify_init1(IN_NONBLOCK);
    check("init", ino >= 0);
    check("empty", read(ino, evs, 1000) == -1 && errno == EAGAIN);
    check("add_invalid", inotify_add_watch(ino, dir, 0) == -1 && errno == EINVAL);
    check("add_nonexistent", inotify_add_watch(ino, "/does/not/exist", IN_ALL_EVENTS) == -1 && errno == ENOENT);
    int wd = inotify_add_watch(ino, dir, IN_ALL_EVENTS);
    check("add", wd > 0);
    check("add_repeated", inotify_add_watch(ino, dir, IN_ALL_EVENTS) == wd);

    write_file(f, "one");
    int k = read_events(ino);
    check("create", has(k, IN_CREATE, "f") && has(k, IN_OPEN, "f") && has(k, IN_MODIFY, "f") &&
                         has(k, IN_CLOSE_WRITE, "f"));
    // Consecutive repeats are coalesced.
    int fd = open(f, O_WRONLY);
    read_events(ino);
    write(fd, "a", 1);
    write(fd, "b", 1);
    close(fd);
    k = read_events(ino);
    int mods = 0;
    for (int i = 0; i < k; i++) mods += evs[i].mask == IN_MODIFY;
    check("coalesces_repeats", mods == 1 && has(k, IN_CLOSE_WRITE, "f"));

    fd = open(f, O_RDONLY);
    char b[8];
    read(fd, b, sizeof b);
    close(fd);
    k = read_events(ino);
    check("read", has(k, IN_OPEN, "f") && has(k, IN_ACCESS, "f") && has(k, IN_CLOSE_NOWRITE, "f"));

    check("chmod", chmod(f, 0600) == 0);
    k = read_events(ino);
    check("attrib", has(k, IN_ATTRIB, "f"));

    check("rename", rename(f, g) == 0);
    k = read_events(ino);
    unsigned c1 = 0, c2 = 1;
    for (int i = 0; i < k; i++) {
        if (evs[i].mask == IN_MOVED_FROM && !strcmp(evs[i].name, "f")) c1 = evs[i].cookie;
        if (evs[i].mask == IN_MOVED_TO && !strcmp(evs[i].name, "g")) c2 = evs[i].cookie;
    }
    check("moved", k == 2 && c1 != 0 && c1 == c2);

    check("mkdir", mkdir(d, 0755) == 0);
    k = read_events(ino);
    check("mkdir_event", has(k, IN_CREATE | IN_ISDIR, "d"));
    check("rmdir", rmdir(d) == 0);
    k = read_events(ino);
    check("rmdir_event", has(k, IN_DELETE | IN_ISDIR, "d"));

    // File watch: the event comes without a name, and the writer is another process.
    int wf = inotify_add_watch(ino, g, IN_MODIFY | IN_DELETE_SELF | IN_ATTRIB);
    check("add_file", wf > 0 && wf != wd);
    pid_t p = fork();
    if (p == 0) {
        usleep(150000);
        write_file(g, "by child");
        _exit(0);
    }
    // Blocking: a poll waits for the child.
    struct pollfd pf = {ino, POLLIN, 0};
    check("poll_waits", poll(&pf, 1, 5000) == 1 && (pf.revents & POLLIN));
    // The writer may still be at it: read once it has finished, so that no event is left out.
    waitpid(p, 0, 0);
    int n = -1;
    check("fionread", ioctl(ino, FIONREAD, &n) == 0 && n > 0);
    k = read_events(ino);
    int own = 0;
    for (int i = 0; i < k; i++) own += evs[i].wd == wf && evs[i].mask == IN_MODIFY && !evs[i].name[0];
    check("file_event", own >= 1);

    // Buffer too small for the event.
    unlink(g);
    char small[8];
    check("small_buffer", read(ino, small, sizeof small) == -1 && errno == EINVAL);
    k = read_events(ino);
    int delete_self = 0, ignored = 0;
    for (int i = 0; i < k; i++) {
        delete_self += evs[i].wd == wf && evs[i].mask == IN_DELETE_SELF;
        ignored += evs[i].wd == wf && evs[i].mask == IN_IGNORED;
    }
    check("delete_self_ignored", delete_self == 1 && ignored == 1 && has(k, IN_DELETE, "g"));
    check("rm_watch", inotify_rm_watch(ino, wd) == 0);
    k = read_events(ino);
    check("rm_ignored", k == 1 && evs[0].mask == IN_IGNORED && evs[0].wd == wd);
    check("rm_again", inotify_rm_watch(ino, wd) == -1 && errno == EINVAL);

    // IN_ONESHOT.
    int w1 = inotify_add_watch(ino, dir, IN_CREATE | IN_ONESHOT);
    write_file(f, "x");
    write_file(g, "y");
    k = read_events(ino);
    check("oneshot", w1 > 0 && k == 2 && evs[0].mask == IN_CREATE && evs[1].mask == IN_IGNORED);
    // What nobody watches is told by counters: they follow a change of mask and a move.
    char h[256], sub[256], moved[256], in[300];
    snprintf(h, sizeof h, "%s/h", dir);
    snprintf(sub, sizeof sub, "%s/h/sub", dir);
    snprintf(moved, sizeof moved, "%s/i", dir);
    mkdir(h, 0755);
    mkdir(sub, 0755);
    int ws = inotify_add_watch(ino, sub, IN_DELETE);
    snprintf(in, sizeof in, "%s/one", sub);
    write_file(in, "x");
    check("not_wanted", read_events(ino) == -1 && errno == EAGAIN);
    check("other_mask", inotify_add_watch(ino, sub, IN_CREATE) == ws);
    unlink(in);
    check("no_longer_wanted", read_events(ino) == -1 && errno == EAGAIN);
    write_file(in, "x");
    k = read_events(ino);
    check("wanted_now", k == 1 && has(k, IN_CREATE, "one"));
    check("added_to_mask", inotify_add_watch(ino, sub, IN_DELETE | IN_MASK_ADD) == ws);
    check("rename_above", rename(h, moved) == 0);
    snprintf(in, sizeof in, "%s/i/sub/one", dir);
    unlink(in);
    write_file(in, "x");
    k = read_events(ino);
    check("follows_the_move", k == 2 && has(k, IN_DELETE, "one") && has(k, IN_CREATE, "one") && evs[0].wd == ws);
    mkdir(h, 0755);
    mkdir(sub, 0755);
    snprintf(in, sizeof in, "%s/two", sub);
    write_file(in, "x");
    check("not_at_the_old_name", read_events(ino) == -1 && errno == EAGAIN);
    unlink(in);
    rmdir(sub);
    rmdir(h);
    snprintf(in, sizeof in, "%s/i/sub/one", dir);
    unlink(in);
    snprintf(in, sizeof in, "%s/i/sub", dir);
    rmdir(in);
    k = read_events(ino);
    check("ends_with_the_folder", k == 2 && has(k, IN_DELETE, "one") && has(k, IN_IGNORED, ""));
    rmdir(moved);
    unlink(f);
    unlink(g);
    rmdir(dir);
    close(ino);
    printf("end %d\n", errors);
    return errors != 0;
}
