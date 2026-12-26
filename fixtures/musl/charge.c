// charge OP...: takes memory in each way a cgroup charges it, step by step. MiB throughout.
//   own:N         touches N of private memory
//   shared:N      touches N of shared memory without a name
//   zeros:N       the same, writing nothing but zeros
//   write:PATH:N  writes N to a new file
//   map:PATH:N:T  maps a new file of N to share, and touches T of it
//   free          unmaps what the last of the others mapped
//   remove:PATH   unlinks it
//   { OP... }     in a child, which then stays; says how it ended if it was killed instead
//   stat          prints what the cgroup says: memory now, its peak and swap in MiB,
//                 and the processes killed
//   sleep:MS      waits
//   signal:N      sends N to itself
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

static void *last;
static size_t length;

static void die(const char *what) { perror(what); exit(3); }

static void map(int flags, int fd, long mb, long touched, int with) {
    length = (size_t)mb << 20;
    last = mmap(NULL, length, PROT_READ | PROT_WRITE, flags, fd, 0);
    if (last == MAP_FAILED) die("mmap");
    memset(last, with, (size_t)touched << 20);
}

static long number(const char *name) {
    char path[64], text[32] = "";
    snprintf(path, sizeof path, "/sys/fs/cgroup/memory.%s", name);
    int fd = open(path, O_RDONLY);
    if (fd < 0 || read(fd, text, sizeof text - 1) < 0) die(path);
    close(fd);
    return atol(text) >> 20;
}

static int kills(void) {
    char text[256] = "";
    int fd = open("/sys/fs/cgroup/memory.events", O_RDONLY);
    if (fd < 0 || read(fd, text, sizeof text - 1) < 0) die("events");
    close(fd);
    char *at = strstr(text, "oom_kill ");
    return at ? atoi(at + 9) : -1;
}

static void step(char *op) {
    char *a = strchr(op, ':'), *b = NULL, *c = NULL;
    if (a) { *a++ = 0; b = strchr(a, ':'); }
    if (b) { *b++ = 0; c = strchr(b, ':'); }
    if (c) *c++ = 0;
    if (!strcmp(op, "own")) map(MAP_PRIVATE | MAP_ANONYMOUS, -1, atol(a), atol(a), 1);
    else if (!strcmp(op, "shared")) map(MAP_SHARED | MAP_ANONYMOUS, -1, atol(a), atol(a), 1);
    else if (!strcmp(op, "zeros")) map(MAP_SHARED | MAP_ANONYMOUS, -1, atol(a), atol(a), 0);
    else if (!strcmp(op, "map")) {
        int fd = open(a, O_RDWR | O_CREAT, 0600);
        if (fd < 0 || ftruncate(fd, atol(b) << 20)) die(a);
        map(MAP_SHARED, fd, atol(b), atol(c), 1);
        close(fd);
    } else if (!strcmp(op, "write")) {
        static char block[1 << 16];
        int fd = open(a, O_WRONLY | O_CREAT | O_TRUNC, 0600);
        if (fd < 0) die(a);
        for (long i = atol(b) * 16; i > 0; i--)
            if (write(fd, block, sizeof block) != sizeof block) die("write");
        close(fd);
    } else if (!strcmp(op, "free")) munmap(last, length);
    else if (!strcmp(op, "remove")) unlink(a);
    else if (!strcmp(op, "sleep")) usleep(atol(a) * 1000);
    else if (!strcmp(op, "signal")) kill(getpid(), atoi(a));
    else if (!strcmp(op, "stat"))
        printf("now=%ld peak=%ld swap=%ld kills=%d\n", number("current"), number("peak"),
               number("swap.current"), kills());
    else exit(2);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "{")) { step(argv[i]); continue; }
        int ready[2];
        char byte = 0;
        if (pipe(ready)) die("pipe");
        pid_t child = fork();
        if (child < 0) die("fork");
        while (++i < argc && strcmp(argv[i], "}"))
            if (!child) step(argv[i]);
        if (!child) {
            write(ready[1], &byte, 1);
            for (;;) pause();
        }
        close(ready[1]);
        if (read(ready[0], &byte, 1) == 0) {
            int status;
            waitpid(child, &status, 0);
            printf("child ended by %d\n", WTERMSIG(status));
        }
        close(ready[0]);
    }
    puts("done");
}
