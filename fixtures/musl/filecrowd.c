// Several processes and threads working on the files of one tree at once: how long each call takes.
// Usage: filecrowd make DIR            a tree of 2,000 small files in folders 4 deep
//        filecrowd run DIR PROCESSES THREADS ROUNDS [UID]
//        filecrowd edit DIR PROCESSES THREADS ROUNDS [UID]   each makes, renames and removes its own
// `run` prints, for each call, the mean in microseconds, and the files per second of them all.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { FOLDERS = 40, FILES = 50, CALLS = 5 };
static const char *NAMES[2][CALLS] = {{"stat", "open", "read", "close", "miss"},
                                      {"create", "write", "close", "rename", "unlink"}};

static struct shared {
    atomic_int ready, go, failed;
    atomic_ullong spent[CALLS], done;
} *all;
static const char *dir;
static int rounds, editing;

static unsigned long long now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000000ull + t.tv_nsec;
}

static void path_of(char *to, int k) {
    sprintf(to, "%s/vendor/pack%02d/src/deep/File%02d.php", dir, k / FILES, k % FILES);
}

static int make(void) {
    char path[300], text[6000];
    memset(text, 'x', sizeof text);
    sprintf(path, "%s/vendor", dir);
    mkdir(path, 0755);
    for (int i = 0; i < FOLDERS; i++) {
        static const char *below[] = {"", "/src", "/src/deep"};
        for (int k = 0; k < 3; k++) {
            sprintf(path, "%s/vendor/pack%02d%s", dir, i, below[k]);
            if (mkdir(path, 0755) && errno != EEXIST) return perror(path), 1;
        }
    }
    for (int k = 0; k < FOLDERS * FILES; k++) {
        path_of(path, k);
        int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
        size_t n = 500 + k * 37 % 5500;
        if (fd < 0 || write(fd, text, n) != (ssize_t)n) return perror(path), 1;
        close(fd);
    }
    return 0;
}

#define TIMED(call, what)                         \
    ({                                            \
        unsigned long long t = now();             \
        __auto_type r = (what);                   \
        spent[call] += now() - t;                 \
        if (r < 0) atomic_fetch_add(&all->failed, 1); \
        r;                                        \
    })

static void read_all(int who, unsigned long long *spent) {
    char path[300], buf[8192];
    struct stat st;
    for (int r = 0; r < rounds; r++)
        for (int i = 0; i < FOLDERS * FILES; i++) {
            // Each in an order of its own.
            path_of(path, (i * 7 + who * 131 + r) % (FOLDERS * FILES));
            TIMED(0, stat(path, &st));
            int fd = TIMED(1, open(path, O_RDONLY | O_CLOEXEC));
            TIMED(2, read(fd, buf, sizeof buf));
            TIMED(3, close(fd));
            strcat(path, "x");
            unsigned long long t = now();
            if (!stat(path, &st)) atomic_fetch_add(&all->failed, 1);
            spent[4] += now() - t;
        }
}

static void edit_all(int who, unsigned long long *spent) {
    char path[300], to[300];
    for (int r = 0; r < rounds; r++)
        for (int i = 0; i < FOLDERS * FILES / 10; i++) {
            path_of(path, i * 10);
            sprintf(strrchr(path, '/'), "/new%d.%d", who, i);
            sprintf(to, "%s.done", path);
            int fd = TIMED(0, open(path, O_CREAT | O_EXCL | O_WRONLY, 0644));
            TIMED(1, write(fd, path, sizeof path));
            TIMED(2, close(fd));
            TIMED(3, rename(path, to));
            TIMED(4, unlink(to));
        }
}

static void *work(void *who) {
    unsigned long long spent[CALLS] = {0};
    atomic_fetch_add(&all->ready, 1);
    while (!all->go) usleep(1000);
    (editing ? edit_all : read_all)((int)(long)who, spent);
    for (int k = 0; k < CALLS; k++) atomic_fetch_add(&all->spent[k], spent[k]);
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 3) return 2;
    dir = argv[2];
    if (!strcmp(argv[1], "make")) return make();
    if (argc < 6) return 2;
    editing = !strcmp(argv[1], "edit");
    int processes = atoi(argv[3]), threads = atoi(argv[4]);
    rounds = atoi(argv[5]);
    all = mmap(0, sizeof *all, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (argc > 6 && (setgid(atoi(argv[6])) || setuid(atoi(argv[6])))) return perror("setuid"), 1;
    for (int p = 0; p < processes; p++)
        if (!fork()) {
            pthread_t t[64];
            for (int k = 0; k < threads; k++) pthread_create(&t[k], 0, work, (void *)(long)(p * threads + k));
            for (int k = 0; k < threads; k++) pthread_join(t[k], 0);
            _exit(0);
        }
    while (all->ready < processes * threads) usleep(1000);
    unsigned long long begin = now();
    all->go = 1;
    while (wait(0) > 0) {}
    double took = (now() - begin) / 1e9;
    double each = (double)processes * threads * rounds * FOLDERS * FILES / (editing ? 10 : 1);
    for (int k = 0; k < CALLS; k++) printf("%s %.1f ", NAMES[editing][k], all->spent[k] / each / 1e3);
    printf("files/s %.0f failed %d\n", each / took, all->failed);
    return 0;
}
