/* Many short processes over the files of the temp FS, as in a build.
 *   forkmany forks DIR N: N children, one in two killed with files open.
 *   forkmany full DIR:    files and forks until there is no more room, then goes on.
 *   forkmany closed DIR:  almost no room left, none needed by the files that are not open.
 *   forkmany idle DIR N:  N files and a child, until the input ends.
 *   forkmany death DIR:   a child dies as it forks (the loader is told to), its siblings go on.
 *   forkmany killed DIR fd|map child|orphan: unlinked files held by a process that is killed.
 */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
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

/* Waits for a line of the test. */
static void step(const char *said) {
    puts(said);
    fflush(stdout);
    char c = 0;
    while (c != '\n')
        if (read(0, &c, 1) != 1) fail("read");
}

#define HELD 300
#define ROUNDS 12

/* Unlinked files that only a process that is then killed has open (or mapped). */
static void take(int map) {
    for (int i = 0; i < HELD; i++) {
        int f = open(name(i), O_RDWR);
        if (f < 0) fail("open");
        if (!map) continue;
        char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
        if (m == MAP_FAILED || *m != 'x') fail("mmap");
        close(f);
    }
}

static void killed(int map, int orphan) {
    if ((errno = make(HELD))) fail("make");
    pid_t w = fork();
    if (w < 0) fail("fork");
    if (!w) _exit(0);
    ends(w);
    for (int r = 0; r < ROUNDS; r++) {
        step("start");
        for (int i = 0; i < HELD; i++)
            if ((errno = make(i))) fail("make");
        int told[2];
        if (pipe(told)) fail("pipe");
        pid_t p = fork();
        if (p < 0) fail("fork");
        if (!p) {
            /* The holder of the files: the child, or its child, with nobody to wait for it. */
            if (orphan) {
                pid_t g = fork();
                if (g < 0) fail("fork");
                if (g) _exit(0);
            }
            take(map);
            pid_t me = getpid();
            if (write(told[1], &me, sizeof me) != sizeof me) _exit(1);
            for (;;) pause();
        }
        pid_t holder;
        if (orphan && ends(p)) fail("child");
        close(told[1]);
        if (read(told[0], &holder, sizeof holder) != sizeof holder) fail("holder");
        close(told[0]);
        for (int i = 0; i < HELD; i++)
            if (unlink(name(i))) fail("unlink");
        step("held");
        if (kill(holder, SIGKILL)) fail("kill");
        if (!orphan && ends(holder) != -SIGKILL) fail("waitpid");
        step("killed");
    }
    puts("killed ok");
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
    else if (!strcmp(v[1], "killed")) killed(!strcmp(v[3], "map"), !strcmp(v[4], "orphan"));
    else death();
    return 0;
}
