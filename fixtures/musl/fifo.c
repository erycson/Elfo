// FIFO (mkfifo): open rendezvous, EOF, EPIPE, large write between processes and poll.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int errors;
static void check(const char *name, int ok) {
    printf("%s %s", name, ok ? "ok" : "FAILED");
    if (!ok) printf(": %s", strerror(errno));
    printf("\n");
    fflush(stdout);
    errors += !ok;
}

static int read_all(int fd, char *dest, int max) {
    int n = 0, r;
    while (n < max && (r = read(fd, dest + n, max - n)) > 0) n += r;
    return n;
}

int main(int argc, char **argv) {
    char path[256];
    snprintf(path, sizeof path, "%s/ff", argc > 1 ? argv[1] : "/tmp");
    unlink(path);
    check("mkfifo", mkfifo(path, 0640) == 0);
    struct stat st;
    check("stat", stat(path, &st) == 0 && S_ISFIFO(st.st_mode) && (st.st_mode & 0777) == 0640);
    check("mkfifo_exists", mkfifo(path, 0600) == -1 && errno == EEXIST);

    // Writer with no reader, without waiting: ENXIO. A reader that does not wait opens.
    check("enxio", open(path, O_WRONLY | O_NONBLOCK) == -1 && errno == ENXIO);
    int l = open(path, O_RDONLY | O_NONBLOCK);
    check("reader_nb", l >= 0);
    char b[64];
    check("eof_without_writer", read(l, b, sizeof b) == 0);
    int e = open(path, O_WRONLY);
    check("writer_with_reader", e >= 0);
    check("empty_eagain", read(l, b, sizeof b) == -1 && errno == EAGAIN);
    struct stat sf;
    check("fstat", fstat(e, &sf) == 0 && S_ISFIFO(sf.st_mode));
    check("write", write(e, "abc", 3) == 3 && write(e, "de", 2) == 2);
    int n = -1;
    check("fionread", ioctl(l, FIONREAD, &n) == 0 && n == 5);
    struct pollfd p = {l, POLLIN, 0};
    check("poll_in", poll(&p, 1, 0) == 1 && (p.revents & POLLIN));
    check("read", read(l, b, sizeof b) == 5 && !memcmp(b, "abcde", 5));
    p.revents = 0;
    check("poll_empty", poll(&p, 1, 0) == 0);
    close(e);
    check("eof_after_close", read(l, b, sizeof b) == 0);
    close(l);

    // No reader: EPIPE.
    int a = open(path, O_RDWR);
    check("rdwr", a >= 0);
    check("rdwr_echo", write(a, "x", 1) == 1 && read(a, b, 1) == 1 && b[0] == 'x');
    int e2 = dup(a);
    close(a);
    close(e2);

    signal(SIGPIPE, SIG_IGN);
    l = open(path, O_RDONLY | O_NONBLOCK);
    e = open(path, O_WRONLY);
    close(l);
    check("epipe", write(e, "x", 1) == -1 && errno == EPIPE);
    close(e);

    // Rendezvous: the child opens for writing and the parent (blocking reader) waits for it.
    pid_t f = fork();
    if (f == 0) {
        usleep(200000);
        int w = open(path, O_WRONLY);
        write(w, "by child", 8);
        close(w);
        _exit(0);
    }
    l = open(path, O_RDONLY);
    check("rendezvous_reader", l >= 0);
    n = read_all(l, b, sizeof b);
    check("read_from_child", n == 8 && !memcmp(b, "by child", 8));
    close(l);
    waitpid(f, 0, 0);

    // The reverse: the writer blocks until a reader shows up, and the large data goes through whole.
    enum { TOTAL = 300000 };
    char *big = malloc(TOTAL), *back = malloc(TOTAL);
    for (int i = 0; i < TOTAL; i++) big[i] = (char)(i * 7 + (i >> 8));
    f = fork();
    if (f == 0) {
        int r = open(path, O_RDONLY);
        int got = read_all(r, back, TOTAL);
        _exit(got == TOTAL && !memcmp(back, big, TOTAL) ? 0 : 1);
    }
    e = open(path, O_WRONLY);
    check("rendezvous_writer", e >= 0);
    int written = 0, r;
    while (written < TOTAL && (r = write(e, big + written, TOTAL - written)) > 0) written += r;
    check("write_big", written == TOTAL);
    close(e);
    int ws = 0;
    waitpid(f, &ws, 0);
    check("big_intact", WIFEXITED(ws) && WEXITSTATUS(ws) == 0);

    // Full non-blocking: partial write and then EAGAIN.
    l = open(path, O_RDONLY | O_NONBLOCK);
    e = open(path, O_WRONLY | O_NONBLOCK);
    int total = 0;
    while ((r = write(e, big, 4096)) > 0) total += r;
    check("full_eagain", r == -1 && errno == EAGAIN && total == 65536);
    p = (struct pollfd){e, POLLOUT, 0};
    check("poll_full", poll(&p, 1, 0) == 0);
    read(l, back, 4096);
    p.revents = 0;
    check("poll_out", poll(&p, 1, 0) == 1 && (p.revents & POLLOUT));
    close(l);
    close(e);

    // Two readers and a writer in different processes: none loses the end.
    f = fork();
    if (f == 0) {
        int w = open(path, O_WRONLY);
        write(w, "end", 3);
        _exit(0);
    }
    l = open(path, O_RDONLY);
    n = read_all(l, b, sizeof b);
    check("child_exits_without_closing", n == 3 && !memcmp(b, "end", 3));
    waitpid(f, 0, 0);
    close(l);

    check("unlink", unlink(path) == 0);
    printf("end %d\n", errors);
    return errors != 0;
}
