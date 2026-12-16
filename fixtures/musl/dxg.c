// The card as WSL2 gives it, in a `--gpus` container of an image with glibc: `/dev/dxg` answers
// the graphics kernel's calls, also in a program executed by a child of a process that used it,
// and NVIDIA's libraries are in the image.
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <unistd.h>

// LX_DXENUMADAPTERS2: with no list, only counts the adapters.
struct adapters {
    uint32_t count;
    uint64_t list;
};

static int adapters(void) {
    int fd = open("/dev/dxg", O_RDWR);
    struct adapters a = {0, 0};
    int ok = fd >= 0 && ioctl(fd, _IOWR(0x47, 0x14, struct adapters), &a) == 0 && a.count > 0;
    if (fd >= 0) close(fd);
    return ok;
}

int main(int argc, char **argv) {
    if (argc > 1) {
        printf("executed %d\n", adapters());
        return 0;
    }
    if (open("/dev/dxg", O_RDWR) < 0) {
        puts("no dxg");
        return 1;
    }
    printf("adapters %d libraries %d\n", adapters(),
           !access("/usr/lib/wsl/lib/libcuda.so.1", R_OK) && !access("/usr/lib/libcuda.so.1", R_OK));
    fflush(stdout);
    pid_t child = fork();
    if (child == 0) {
        execl(argv[0], argv[0], "executed", (char *)0);
        _exit(1);
    }
    int status = 0;
    waitpid(child, &status, 0);
    printf("status %d\n", status);
    return 0;
}
