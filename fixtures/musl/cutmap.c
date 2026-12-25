/* A mapping shows what other processes, and the process itself, cut from its file and wrote again.
 * cutmap DIR: a directory it may write in.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define SIZE (3 << 20)
static int bad;
#define OK(x)                                                                  \
    do {                                                                       \
        if (!(x)) {                                                            \
            printf("line %d: %s (errno %d)\n", __LINE__, #x, errno);           \
            bad = 1;                                                           \
        }                                                                      \
    } while (0)

static char data[SIZE];

static void fill(const char *name, int flags, char with) {
    int fd = open(name, O_WRONLY | flags, 0644);
    memset(data, with, SIZE);
    OK(fd >= 0 && write(fd, data, SIZE) == SIZE);
    close(fd);
}

static int all(volatile char *m, char with) {
    for (long i = 0; i < SIZE; i += 4096)
        if (m[i] != with)
            return 0;
    return 1;
}

int main(int argc, char **argv) {
    if (argc != 2 || chdir(argv[1]))
        return 2;
    fill("other", O_CREAT, '-');
    fill("mapped", O_CREAT, 'a');
    int fd = open("mapped", O_RDWR);
    volatile char *m = mmap(0, SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    volatile char *p = mmap(0, SIZE, PROT_READ, MAP_PRIVATE, fd, 0);
    OK(m != MAP_FAILED && p != MAP_FAILED);
    OK(all(m, 'a') && all(p, 'a'));

    /* The process itself. */
    fill("mapped", O_TRUNC, 'b');
    OK(all(m, 'b') && all(p, 'b'));

    /* Another one, which cuts the file by its name and by a descriptor. */
    for (int way = 0; way < 2; way++) {
        char with = 'c' + way;
        pid_t child = fork();
        if (child == 0) {
            if (way == 1)
                OK(!truncate("mapped", 100));
            fill("mapped", way == 0 ? O_TRUNC : 0, with);
            _exit(bad);
        }
        int status = -1;
        OK(waitpid(child, &status, 0) == child && status == 0);
        /* Any open is when the loader looks. */
        int o = open("other", O_RDONLY);
        OK(o >= 0);
        close(o);
        OK(all(m, with) && all(p, with));
        m[SIZE - 1] = 'z';
        char c = 0;
        OK(pread(fd, &c, 1, SIZE - 1) == 1 && c == 'z');
    }
    puts(bad ? "cutmap failed" : "cutmap ok");
    return bad;
}
