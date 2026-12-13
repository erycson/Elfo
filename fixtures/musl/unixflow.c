// A large stream over a non-blocking AF_UNIX socket, as `COPY FROM STDIN` sends it.
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

#define TOTAL (4 * 1024 * 1024)

static void nonblock(int fd) { fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK); }

static unsigned char at(long i) { return (unsigned char)(i * 7 + i / 8192); }

int main(void) {
    struct sockaddr_un a = {AF_UNIX, "\0unixflow"}; // abstract: no file needed
    int l = socket(AF_UNIX, SOCK_STREAM, 0);
    if (bind(l, (void *)&a, sizeof a) || listen(l, 1)) return perror("listen"), 1;
    if (fork() == 0) {
        int c = socket(AF_UNIX, SOCK_STREAM, 0);
        if (connect(c, (void *)&a, sizeof a)) return perror("connect"), 1;
        nonblock(c);
        unsigned char b[8192];
        long done = 0;
        while (done < TOTAL) {
            for (int k = 0; k < (int)sizeof b; k++) b[k] = at(done + k);
            long n = send(c, b, sizeof b, 0);
            if (n > 0) {
                done += n;
            } else if (errno == EAGAIN) {
                struct pollfd p = {c, POLLIN | POLLOUT, 0};
                if (poll(&p, 1, 5000) == 0) return printf("send stalled at %ld\n", done), 1;
            } else {
                return perror("send"), 1;
            }
        }
        return 0;
    }
    int s = accept(l, 0, 0);
    nonblock(s);
    unsigned char b[5000];
    long got = 0, bad = -1;
    for (;;) {
        long n = recv(s, b, sizeof b, 0);
        if (n == 0) break;
        if (n < 0) {
            struct pollfd p = {s, POLLIN, 0};
            if (errno != EAGAIN || poll(&p, 1, 8000) <= 0) break;
            continue;
        }
        for (long k = 0; k < n; k++)
            if (bad < 0 && b[k] != at(got + k)) bad = got + k;
        got += n;
    }
    int status;
    wait(&status);
    printf("got %ld bad %ld status %d\n", got, bad, status);
    return 0;
}
