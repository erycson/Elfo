// Several containers, processes and threads after the same names at once: of all that try, only one
// may make, link, take or remove each, and who replaces a file never leaves the name without one.
// Usage: filerace make DIR ROUNDS
//        filerace run DIR CONTAINERS ID PROCESSES THREADS ROUNDS   ID: 0 up to CONTAINERS
//        filerace check DIR CONTAINERS PROCESSES THREADS ROUNDS
//        filerace all DIR 1 0 PROCESSES THREADS ROUNDS   the three, in one container
//        filerace gate DIR                               who may go through a folder, as it changes
//        filerace mapped FILE FILE                       files of the image, mapped and then changed
//        filerace hold                                   waits to be killed
// `run` prints how many times its workers won each name; those of all the containers add up to
// ROUNDS. `bad` counts what no Linux file system does; stderr says what it was.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { EXCL, MKDIR, LINK, RENAME, UNLINK, RMDIR, KINDS };
static const char *KIND[KINDS] = {"excl", "mkdir", "link", "rename", "unlink", "rmdir"};
enum { PAGE = 6000, RECORD = 16 };

static struct shared {
    atomic_int ready, go, bad, won[KINDS];
} *all;
static const char *dir;
static int containers, id, processes, threads, rounds;

static void bad(const char *what, ...) {
    va_list args;
    char text[200];
    va_start(args, what);
    int e = errno, n = vsnprintf(text, sizeof text, what, args);
    va_end(args);
    if (atomic_fetch_add(&all->bad, 1) < 20) fprintf(stderr, "bad: %.*s (errno %d)\n", n, text, e);
}

static char *at(char *to, const char *kind, int k) {
    sprintf(to, "%s/%s-%d", dir, kind, k);
    return to;
}

// A win, a loss with the error Linux gives for it, or what never happens.
static void tried(int kind, int k, int r, int loss) {
    if (r == 0) atomic_fetch_add(&all->won[kind], 1);
    else if (errno != loss) bad("%s %d", KIND[kind], k);
}

static void put(const char *path, int flags, const char *data, int n) {
    int fd = open(path, O_CREAT | O_WRONLY | flags, 0644);
    if (fd < 0 || write(fd, data, n) != n || close(fd)) bad("put %s", path);
}

// The file at `path` is whole, and all of one writer.
static void whole(const char *path) {
    char got[PAGE + 1];
    struct stat s;
    int fd = open(path, O_RDONLY);
    if (fd < 0) return bad("the name being replaced has no file");
    int n = read(fd, got, sizeof got);
    if (n != PAGE) bad("the file being replaced has %d bytes", n);
    for (int i = 1; i < n; i++)
        if (got[i] != got[0]) return bad("the file being replaced is mixed at %d", i);
    if (fstat(fd, &s) || s.st_size != PAGE) bad("the size of the file being replaced");
    close(fd);
    if (stat(path, &s) || s.st_size != PAGE) bad("stat of the name being replaced");
}

struct work {
    int me;
    // Of the process: read in turns by its threads, which share the position.
    int shared;
    unsigned char *taken;
};

static void *worker(void *arg) {
    struct work *w = arg;
    char a[300], b[300], page[PAGE], record[RECORD + 1];
    memset(page, 'a' + w->me % 26, sizeof page);
    sprintf(b, "%s/log", dir);
    int log = open(b, O_WRONLY | O_APPEND);
    if (log < 0) bad("open of the log");
    atomic_fetch_add(&all->ready, 1);
    while (!atomic_load(&all->go)) usleep(200);
    for (int k = 0; k < rounds; k++) {
        int fd = open(at(a, "excl", k), O_CREAT | O_EXCL | O_WRONLY, 0644);
        tried(EXCL, k, fd < 0 ? -1 : 0, EEXIST);
        if (fd >= 0 && (write(fd, page, 1) != 1 || close(fd))) bad("write of excl %d", k);
        struct stat s;
        if (stat(a, &s)) bad("excl %d is not there", k);

        tried(MKDIR, k, mkdir(at(a, "mkdir", k), 0755), EEXIST);
        if (stat(a, &s) || !S_ISDIR(s.st_mode)) bad("mkdir %d is not there", k);

        sprintf(b, "%s/target", dir);
        tried(LINK, k, link(b, at(a, "link", k)), EEXIST);

        sprintf(b, "%s/mine-%d", dir, w->me);
        tried(RENAME, k, rename(at(a, "rename", k), b), ENOENT);
        tried(UNLINK, k, unlink(at(a, "unlink", k)), ENOENT);
        tried(RMDIR, k, rmdir(at(a, "rmdir", k)), ENOENT);

        // One name replaced all the time.
        sprintf(a, "%s/new-%d", dir, w->me);
        sprintf(b, "%s/current", dir);
        put(a, O_TRUNC, page, sizeof page);
        if (rename(a, b)) bad("rename over the file");
        whole(b);

        // One name made and removed all the time.
        sprintf(a, "%s/churn", dir);
        if ((fd = open(a, O_CREAT | O_RDWR, 0644)) < 0) bad("open that makes the file");
        else close(fd);
        if (unlink(a) && errno != ENOENT) bad("unlink of the file others remove");

        snprintf(record, sizeof record, "%04d %09d\n", w->me, k);
        if (write(log, record, RECORD - 1) != RECORD - 1) bad("append");

        // The first bytes of a file, written by all at once, each to its place.
        if ((fd = open(at(a, "fresh", k), O_CREAT | O_WRONLY, 0644)) < 0) bad("open of fresh %d", k);
        if (pwrite(fd, &w->me, sizeof w->me, w->me * sizeof w->me) != sizeof w->me) bad("fresh %d", k);
        close(fd);

        // The position moves on for one at a time, and pread does not move it.
        int i;
        if (read(w->shared, &i, sizeof i) == sizeof i) {
            if (i < 0 || i >= threads * rounds) bad("read a place of %d", i);
            else if (__atomic_fetch_add(&w->taken[i], 1, __ATOMIC_RELAXED)) bad("read %d twice", i);
        } else bad("the shared position is past the end");
        if (pread(w->shared, &i, sizeof i, k * sizeof i) != sizeof i || i != k) bad("pread %d", k);
    }
    close(log);
    return NULL;
}

static void process(int p) {
    pthread_t t[64];
    struct work w[64];
    char name[300];
    int first = (id * processes + p) * threads, *numbers = malloc(threads * rounds * sizeof(int));
    sprintf(name, "%s/numbers-%d", dir, first);
    for (int i = 0; i < threads * rounds; i++) numbers[i] = i;
    put(name, 0, (char *)numbers, threads * rounds * sizeof(int));
    int shared = open(name, O_RDONLY);
    unsigned char *taken = calloc(threads * rounds, 1);
    for (int i = 0; i < threads; i++) {
        w[i] = (struct work){first + i, shared, taken};
        pthread_create(&t[i], NULL, worker, &w[i]);
    }
    for (int i = 0; i < threads; i++) pthread_join(t[i], NULL);
    for (int i = 0; i < threads * rounds; i++)
        if (taken[i] != 1) bad("%d of the shared position read %d times", i, taken[i]);
    exit(0);
}

static int make(void) {
    char a[300], page[PAGE];
    if (mkdir(dir, 0755)) bad("mkdir");
    memset(page, 'z', sizeof page);
    for (int k = 0; k < rounds; k++) {
        put(at(a, "rename", k), O_EXCL, "x", 1);
        put(at(a, "unlink", k), O_EXCL, "x", 1);
        if (mkdir(at(a, "rmdir", k), 0755)) bad("mkdir");
    }
    sprintf(a, "%s/target", dir), put(a, O_EXCL, "x", 1);
    sprintf(a, "%s/log", dir), put(a, O_EXCL, "", 0);
    sprintf(a, "%s/current", dir), put(a, O_EXCL, page, sizeof page);
    return 0;
}

static int run(void) {
    char a[300];
    int workers = processes * threads;
    for (int p = 0; p < processes; p++)
        if (fork() == 0) process(p);
    while (atomic_load(&all->ready) < workers && !atomic_load(&all->bad)) usleep(1000);
    put(at(a, "ready", id), O_EXCL, "", 0);
    for (int c = 0; c < containers; c++)
        while (access(at(a, "ready", c), F_OK)) usleep(1000);
    atomic_store(&all->go, 1);
    for (int p = 0, st; p < processes; p++)
        if (wait(&st) < 0 || st) bad("a process ended with %x", st);
    for (int i = 0; i < KINDS; i++) printf("%s %d ", KIND[i], atomic_load(&all->won[i]));
    return 0;
}

static int check(void) {
    char a[300], b[300], line[RECORD];
    struct stat s;
    int workers = containers * processes * threads, records = 0, *next = calloc(workers, sizeof(int));
    sprintf(a, "%s/target", dir);
    if (stat(a, &s) || (int)s.st_nlink != rounds + 1) bad("the target has %d links", (int)s.st_nlink);
    for (int k = 0; k < rounds; k++) {
        if (stat(at(a, "excl", k), &s) || s.st_size != 1) bad("excl %d", k);
        if (stat(at(a, "link", k), &s)) bad("link %d", k);
        for (int i = RENAME; i < KINDS; i++)
            if (!stat(at(a, KIND[i], k), &s) || errno != ENOENT) bad("%s %d is there", KIND[i], k);
    }
    sprintf(a, "%s/current", dir);
    whole(a);
    sprintf(a, "%s/log", dir);
    int fd;
    for (int k = 0, i; k < rounds; k++) {
        if ((fd = open(at(b, "fresh", k), O_RDONLY)) < 0) bad("fresh %d is not there", k);
        for (int w = 0; w < workers; w++)
            if (read(fd, &i, sizeof i) != sizeof i || i != w) bad("fresh %d lacks what %d wrote", k, w);
        close(fd);
    }
    fd = open(a, O_RDONLY);
    while (read(fd, line, RECORD - 1) == RECORD - 1) {
        int w, k;
        line[RECORD - 1] = 0;
        // Each worker's records are all there, in its order.
        if (sscanf(line, "%d %d", &w, &k) != 2 || w >= workers || next[w]++ != k) bad("log: %s", line);
        records++;
    }
    if (records != workers * rounds) bad("the log has %d records", records);
    return 0;
}

// What a process that is not root gets from the file, each time it is asked: its errno.
static void visit(int ask, int answer) {
    char path[300], c;
    sprintf(path, "%s/a/b/file", dir);
    if (setgid(1000) || setuid(1000)) bad("the ids");
    while (read(ask, &c, 1) == 1) {
        int fd = open(path, O_RDONLY);
        c = fd < 0 ? errno : 0;
        if (fd >= 0) close(fd);
        if (write(answer, &c, 1) != 1) bad("the answer");
    }
    _exit(0);
}

// A folder that stops letting somebody through does it for who went through before, whatever made it so.
static void gate(void) {
    char a[300], b[300], other[300], old[300], path[300];
    int ask[2], answer[2];
    sprintf(a, "%s/a", dir), sprintf(b, "%s/a/b", dir);
    sprintf(other, "%s/other", dir), sprintf(old, "%s/old", dir);
    if (mkdir(dir, 0755) || mkdir(a, 0755) || mkdir(b, 0755)) bad("the folders");
    if (mkdir(other, 0700) || chmod(other, 0700)) bad("the other folder");
    sprintf(path, "%s/other/b", dir);
    if (mkdir(path, 0755)) bad("the folder in the other one");
    sprintf(path, "%s/other/b/file", dir), put(path, 0, "x", 1);
    sprintf(path, "%s/a/b/file", dir), put(path, 0, "x", 1);
    if (pipe(ask) || pipe(answer)) bad("the pipes");
    pid_t child = fork();
    if (!child) close(ask[1]), visit(ask[0], answer[1]);
#define EXPECT(what, error) do { \
        char c = 0; \
        for (int i = 0; i < 2; i++) \
            if (write(ask[1], &c, 1) != 1 || read(answer[0], &c, 1) != 1 || c != (error)) \
                errno = c, bad("%s", what); \
    } while (0)
    EXPECT("the first look", 0);
    if (chmod(a, 0700)) bad("chmod");
    EXPECT("a folder closed by chmod", EACCES);
    if (chmod(a, 0711)) bad("chmod");
    EXPECT("a folder opened by chmod", 0);
    if (chown(b, 1000, 1000) || chmod(b, 0700)) bad("chown");
    EXPECT("a folder given to the user", 0);
    if (chown(b, 0, 0)) bad("chown");
    EXPECT("a folder taken from the user", EACCES);
    if (chmod(b, 0755)) bad("chmod");
    EXPECT("a folder opened again", 0);
    if (rename(a, old) || rename(other, a)) bad("rename");
    EXPECT("another folder under the same name", EACCES);
    if (rename(a, other) || rename(old, a)) bad("rename");
    EXPECT("the first folder under its name again", 0);
    if (syscall(SYS_renameat2, AT_FDCWD, a, AT_FDCWD, other, 2)) bad("exchange");
    EXPECT("a folder that changed places", EACCES);
    if (syscall(SYS_renameat2, AT_FDCWD, a, AT_FDCWD, other, 2)) bad("exchange");
    EXPECT("a folder that changed places back", 0);
    if (rename(a, old) || mkdir(a, 0700) || rename(a, other) == 0) bad("a new folder");
    EXPECT("a new folder under the same name", EACCES);
    if (rmdir(a)) bad("rmdir");
    EXPECT("no folder", ENOENT);
    if (symlink("old", a)) bad("symlink");
    EXPECT("a link to the first folder", 0);
    if (chmod(old, 0700)) bad("chmod");
    EXPECT("a link to a closed folder", EACCES);
    close(ask[1]);
    waitpid(child, NULL, 0);
}

// What the file has at `at`, for this process, for another and by a mapping made now.
static void has(int fd, int at, char c, const char *what) {
    char got = 0;
    int st;
    if (pread(fd, &got, 1, at) != 1 || got != c) bad("%s: read %d", what, got);
    if (!fork()) _exit(pread(fd, &got, 1, at) != 1 || got != c);
    if (wait(&st) < 0 || st) bad("%s: read by another", what);
    char *m = mmap(NULL, at + 1, PROT_READ, MAP_PRIVATE, fd, 0);
    if (m == MAP_FAILED || m[at] != c) bad("%s: mapped", what);
    munmap(m, at + 1);
}

// A file of the image, all of 'i', that is mapped and then changed in each way there is.
static void mapped(const char *path) {
    struct stat s;
    int fd = open(path, O_RDWR), far = 9000;
    if (fd < 0 || fstat(fd, &s)) return bad("the file");
    char *own = mmap(NULL, s.st_size, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    char *view = mmap(NULL, s.st_size, PROT_READ, MAP_SHARED, fd, 0);
    if (own == MAP_FAILED || view == MAP_FAILED) return bad("mmap");
    has(fd, far, 'i', "mapped");
    own[0] = 'p';
    has(fd, 0, 'i', "written in private");
    if (pwrite(fd, "w", 1, far) != 1) bad("pwrite");
    has(fd, far, 'w', "written");
    if (view[far] != 'w' || view[0] != 'i' || own[0] != 'p') bad("the views of what was written");
    munmap(own, s.st_size);
    if (mprotect(view, s.st_size, PROT_READ | PROT_WRITE)) bad("mprotect");
    view[1] = 'v';
    has(fd, 1, 'v', "written by the mapping");
    if (ftruncate(fd, 0) || ftruncate(fd, s.st_size)) bad("ftruncate");
    has(fd, far, 0, "cut and grown");
    if (view[1]) bad("the view of what was cut");
    close(fd);
}

// The same with a mapping that may write from the start of it, and with a cut.
static void mapped_to_write(const char *path) {
    int fd = open(path, O_RDWR);
    char *own = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
    if (fd < 0 || own == MAP_FAILED || own[5] != 'i') return bad("mmap");
    char *view = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (view == MAP_FAILED) return bad("mmap to write");
    view[5] = 'v';
    has(fd, 5, 'v', "written by a mapping");
    if (ftruncate(fd, 100) || ftruncate(fd, 10000)) bad("ftruncate");
    has(fd, 5, 'v', "before the cut");
    has(fd, 200, 0, "after the cut");
    close(fd);
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "hold")) return pause();
    all = mmap(NULL, sizeof *all, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    int n[5] = {0};
    for (int i = 3; i < argc && i < 8; i++) n[i - 3] = atoi(argv[i]);
    dir = argv[2];
    if (argc == 3 && !strcmp(argv[1], "gate")) gate();
    else if (argc == 4 && !strcmp(argv[1], "mapped")) mapped(argv[2]), mapped_to_write(argv[3]);
    else if (argc == 4 && !strcmp(argv[1], "make")) rounds = n[0], make();
    else if (argc == 8) {
        int whole = !strcmp(argv[1], "all");
        containers = n[0], id = n[1], processes = n[2], threads = n[3], rounds = n[4];
        if (whole) make();
        run();
        if (whole) check();
    }
    else if (argc == 7) containers = n[0], processes = n[1], threads = n[2], rounds = n[3], check();
    else return 2;
    printf("bad %d\n", atomic_load(&all->bad));
    return 0;
}
