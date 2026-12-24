// F_GETFL of what an open made has O_LARGEFILE, which x86-64 puts in every one; argv[1] is a folder.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#define LARGE 0100000

static int failed;

static void is(int line, int fd, int flags) {
    int got = fd < 0 ? fd : (int)syscall(SYS_fcntl, fd, F_GETFL);
    if (got != flags) {
        printf("line %d: fd %d has %o, not %o\n", line, fd, got, flags);
        failed = 1;
    }
}
#define IS(fd, flags) is(__LINE__, fd, flags)

int main(int argc, char **argv) {
    if (argc < 2 || chdir(argv[1]))
        return 2;
    // The raw call: musl adds the flag itself.
#define OPEN(path, flags) (int)syscall(SYS_open, path, flags, 0644)
    int fd = OPEN("file", O_CREAT | O_WRONLY | O_APPEND);
    IS(fd, LARGE | O_WRONLY | O_APPEND);
    IS(dup(fd), LARGE | O_WRONLY | O_APPEND);
    // F_SETFL neither drops nor needs it.
    fcntl(fd, F_SETFL, O_APPEND);
    IS(fd, LARGE | O_WRONLY | O_APPEND);
    IS(OPEN("file", O_RDONLY), LARGE);
    IS(OPEN(".", O_RDONLY), LARGE);
    IS(OPEN("/proc/self/status", O_RDONLY), LARGE);
    IS(OPEN("/dev/null", O_RDWR), LARGE | O_RDWR);
    IS((int)syscall(SYS_memfd_create, "m", 0), LARGE | O_RDWR);
    mkfifo("fifo", 0600);
    IS(OPEN("fifo", O_RDWR), LARGE | O_RDWR);
    // Nothing of these was opened by name.
    int p[2], s[2];
    if (pipe(p) || socketpair(AF_UNIX, SOCK_STREAM, 0, s))
        return 2;
    IS(p[0], O_RDONLY);
    IS(p[1], O_WRONLY);
    IS(s[0], O_RDWR);
    IS(OPEN("file", O_PATH), O_PATH);
    puts(failed ? "largefile failed" : "largefile ok");
    return failed;
}
