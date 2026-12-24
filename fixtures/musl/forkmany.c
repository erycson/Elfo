/* Many short processes over the files of the temp FS, as in a build.
 *   forkmany forks DIR N: N children, one in two killed with files open.
 *   forkmany full DIR:    files and forks until there is no more room, then goes on.
 *   forkmany closed DIR:  almost no room left, none needed by the files that are not open.
 *   forkmany idle DIR N:  N files and a child, until the input ends.
 *   forkmany death DIR:   a child dies as it forks (the loader is told to), its siblings go on.
 */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define FILES 300
#define OPEN 20

static const char *dir;

static void fail(const char *what) {
    printf("%s: %s\n", what, strerror(errno));
    exit(1);
}

static char *name(int i) {
    static char p[256];
    snprintf(p, sizeof p, "%s/f%d", dir, i);
    return p;
}

/* The errno of making file i, or 0. */
static int make(int i) {
    int f = open(name(i), O_CREAT | O_RDWR | O_TRUNC, 0644);
    if (f < 0) return errno;
    int e = write(f, "x", 1) == 1 ? 0 : errno;
    close(f);
    return e;
}

static int ends(pid_t p) {
    int s;
    if (waitpid(p, &s, 0) != p) fail("waitpid");
    return WIFSIGNALED(s) ? -WTERMSIG(s) : WEXITSTATUS(s);
}

static void forks(int n) {
    int held[OPEN];
    for (int i = 0; i < FILES; i++)
        if ((errno = make(i))) fail("make");
    for (int i = 0; i < OPEN; i++)
        if ((held[i] = open(name(i), O_RDONLY)) < 0) fail("open");
    for (int i = 0; i < n; i++) {
        pid_t p = fork();
        if (p < 0) fail("fork");
        if (!p) {
            for (int k = 0; k < OPEN; k++)
                if (open(name(100 + k), O_RDONLY) < 0) _exit(1);
            if (i % 2) kill(getpid(), SIGKILL);
            _exit(0);
        }
        int e = ends(p);
        if (e != (i % 2 ? -SIGKILL : 0)) {
            printf("child %d: %d\n", i, e);
            exit(1);
        }
    }
    puts("forks ok");
}

static void full(void) {
    /* Every process adds a little for each open file: at some point there is no room for one
     * more. */
    int n = 0, e, held[10 * OPEN];
    for (; n < 10 * OPEN; n++) {
        if ((errno = make(n))) fail("make");
        if ((held[n] = open(name(n), O_RDONLY)) < 0) fail("open");
    }
    while (!(e = make(n))) n++;
    if (e != ENOSPC && e != ENOMEM) fail("make until full");
    int living = 0;
    pid_t kids[64];
    for (; living < 64; living++) {
        pid_t p = fork();
        if (p < 0) break;
        if (!p) {
            pause();
            _exit(0);
        }
        kids[living] = p;
    }
    if (living == 64) {
        puts("fork never failed");
        exit(1);
    }
    if (errno != ENOMEM) fail("fork");
    for (int i = 0; i < living; i++) kill(kids[i], SIGKILL);
    for (int i = 0; i < living; i++) ends(kids[i]);
    for (int i = 0; i < 10 * OPEN; i++) close(held[i]);
    for (int i = 0; i < n; i++)
        if (unlink(name(i))) fail("unlink");
    unlink(name(n));
    /* With the room back, all works again. */
    if ((errno = make(0))) fail("make again");
    pid_t p = fork();
    if (p < 0) fail("fork again");
    if (!p) _exit(7);
    if (ends(p) != 7) fail("child");
    puts("full ok");
}

static void closed(void) {
    int n = 0;
    while (!make(n)) n++;
    /* Room for a few files, and much less than one entry for each of the others. */
    for (int i = 0; i < 4; i++)
        if (unlink(name(--n))) fail("unlink");
    pid_t kids[64];
    for (int i = 0; i < 64; i++) {
        if ((kids[i] = fork()) < 0) {
            printf("fork %d over %d files: %s\n", i, n, strerror(errno));
            exit(1);
        }
        if (!kids[i]) {
            pause();
            _exit(0);
        }
    }
    for (int i = 0; i < 64; i++) {
        kill(kids[i], SIGKILL);
        ends(kids[i]);
    }
    puts("closed ok");
}

static void idle(int n) {
    for (int i = 0; i < n; i++)
        if ((errno = make(i))) fail("make");
    pid_t p = fork();
    if (p < 0) fail("fork");
    if (!p) {
        /* What it takes is the file it opens. */
        if (open(name(n / 2), O_RDONLY) < 0) fail("open");
        puts("ready");
        fflush(stdout);
        pause();
    }
    char c;
    while (read(0, &c, 1) > 0) {}
    kill(p, SIGKILL);
    ends(p);
}

static void death(void) {
    if ((errno = make(0))) fail("make");
    /* The first child is process 2. */
    pid_t p = fork();
    if (!p) {
        fork();
        _exit(0);
    }
    printf("ended by %d\n", -ends(p));
    for (int i = 1; i < 5; i++) {
        if ((errno = make(i))) fail("make after");
        p = fork();
        if (p < 0) fail("fork after");
        if (!p) _exit(access(name(i), F_OK) ? 1 : 0);
        if (ends(p)) fail("child after");
    }
    puts("death ok");
}

int main(int c, char **v) {
    if (c < 3) return 2;
    dir = v[2];
    if (!strcmp(v[1], "forks")) forks(atoi(v[3]));
    else if (!strcmp(v[1], "full")) full();
    else if (!strcmp(v[1], "closed")) closed();
    else if (!strcmp(v[1], "idle")) idle(atoi(v[3]));
    else death();
    return 0;
}
