/* A file of an NFS volume used through a shared mapping and a record lock.
 * nfsmm map FILE: prints the start of the file as mapped, writes "MAPPED" there and syncs,
 *   then writes "LATER" at 8192 and only unmaps.
 * nfsmm lock FILE: takes a write lock on the file without waiting.
 * nfsmm linger FILE: writes "UNSYNC" through the mapping and sleeps without syncing. */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 3)
        return 2;
    int fd = open(argv[2], O_RDWR);
    if (fd < 0) {
        perror("open");
        return 1;
    }
    if (strcmp(argv[1], "lock") == 0) {
        struct flock l = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
        if (fcntl(fd, F_SETLK, &l) != 0) {
            printf("locked elsewhere %d\n", errno);
            return 0;
        }
        printf("locked\n");
        return 0;
    }
    char *p = mmap(NULL, 3 * 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (p == MAP_FAILED) {
        perror("mmap");
        return 1;
    }
    if (strcmp(argv[1], "linger") == 0) {
        memcpy(p, "UNSYNC", 6);
        sleep(30);
        return 0;
    }
    printf("%.6s %c\n", p, p[8192]);
    memcpy(p, "MAPPED", 6);
    if (msync(p, 4096, MS_SYNC) != 0) {
        perror("msync");
        return 1;
    }
    char back[7] = {0};
    pread(fd, back, 6, 0);
    printf("synced %s\n", back);
    memcpy(p + 8192, "LATER", 5);
    munmap(p, 3 * 4096);
    close(fd);
    return 0;
}
