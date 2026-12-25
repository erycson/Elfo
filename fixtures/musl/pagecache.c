/* Maps memory of each kind and touches all of it: the pages of a file on a disk are cache, for
 * which nobody is killed; the others are the program's.
 * pagecache KIND MEGABYTES [FILE] */
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
    const char *kind = argv[1];
    size_t len = (size_t)atoi(argv[2]) << 20;
    int fd = -1, flags = MAP_SHARED, write = 1;
    if (argc > 3) fd = open(argv[3], O_RDWR);
    if (!strcmp(kind, "read")) flags = MAP_PRIVATE, write = 0;
    if (!strcmp(kind, "copy")) flags = MAP_PRIVATE;
    if (!strcmp(kind, "anonymous")) flags |= MAP_ANONYMOUS;
    if (!strcmp(kind, "memfd")) {
        fd = memfd_create("m", 0);
        ftruncate(fd, len);
    }
    unsigned char *p = mmap(NULL, len, PROT_READ | PROT_WRITE, flags, fd, 0);
    if (p == MAP_FAILED) {
        perror("mmap");
        return 1;
    }
    unsigned long sum = 0;
    /* Twice: a page that went out comes back. */
    for (int round = 0; round < 2; round++)
        for (size_t i = 0; i < len; i += 4096) {
            if (write) p[i] = (unsigned char)(i >> 12) + round;
            sum += p[i];
        }
    printf("%s touched %zu MB\n", kind, len >> 20);
    /* The killer may take a moment to look, and sees what is in use. */
    if (write && !(flags == MAP_SHARED && argc > 3))
        for (time_t end = time(NULL) + 20; time(NULL) < end; usleep(1000))
            for (size_t i = 0; i < len; i += 4096) p[i]++;
    return sum == 0;
}
