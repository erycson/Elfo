/* An AF_UNIX end closed with something it had not read: the other one reads what it was sent, then
 * ECONNRESET once, then the end (net/unix/af_unix.c, unix_release_sock). */
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *name(int e) {
    switch (e) {
    case 0: return "0";
    case EAGAIN: return "EAGAIN";
    case ECONNRESET: return "ECONNRESET";
    case EPIPE: return "EPIPE";
    default: return strerror(e);
    }
}

static void bits(int fd) {
    struct pollfd p = {fd, POLLIN | POLLOUT | POLLRDHUP, 0};
    poll(&p, 1, 2000);
    printf(" [%s%s%s%s%s]", p.revents & POLLIN ? "i" : "", p.revents & POLLOUT ? "o" : "",
           p.revents & POLLERR ? "E" : "", p.revents & POLLHUP ? "H" : "",
           p.revents & POLLRDHUP ? "R" : "");
}

static void receive(int fd) {
    char b[64];
    ssize_t n = recv(fd, b, sizeof b, 0);
    printf(" %s", n > 0 ? "data" : n == 0 ? "end" : name(errno));
}

/* What the end that is left sees. */
static void report(const char *what, int fd) {
    printf("%s:", what);
    bits(fd);
    for (int i = 0; i < 3; i++) receive(fd);
    bits(fd);
    ssize_t n = send(fd, "x", 1, MSG_NOSIGNAL);
    printf(" send=%s\n", n < 0 ? name(errno) : "ok");
    close(fd);
}

static void two(int s[2], int kind) {
    if (socketpair(AF_UNIX, kind, 0, s)) perror("socketpair");
}

static int listener(struct sockaddr_un *a, const char *path) {
    memset(a, 0, sizeof *a);
    a->sun_family = AF_UNIX;
    strcpy(a->sun_path, path);
    unlink(path);
    int l = socket(AF_UNIX, SOCK_STREAM, 0);
    if (bind(l, (void *)a, sizeof *a) || listen(l, 5)) perror("listen");
    return l;
}

int main(int argc, char **argv) {
    int s[2];
    char b[64];
    setvbuf(stdout, NULL, _IONBF, 0);
    const char *path = argc > 1 ? argv[1] : "/tmp/sockreset";

    two(s, SOCK_STREAM);
    close(s[1]);
    report("nothing unread", s[0]);

    two(s, SOCK_STREAM);
    write(s[0], "abc", 3);
    read(s[1], b, 3);
    close(s[1]);
    report("all read", s[0]);

    two(s, SOCK_STREAM);
    write(s[0], "abc", 3);
    close(s[1]);
    report("unread", s[0]);

    two(s, SOCK_STREAM);
    write(s[0], "abc", 3);
    read(s[1], b, 1);
    write(s[1], "de", 2);
    close(s[1]);
    report("part read, data first", s[0]);

    two(s, SOCK_STREAM);
    write(s[0], "abc", 3);
    close(s[1]);
    int e = 0;
    socklen_t n = sizeof e;
    getsockopt(s[0], SOL_SOCKET, SO_ERROR, &e, &n);
    printf("SO_ERROR %s\n", name(e));
    report("then", s[0]);

    /* Ending only the writing is not a close, whatever is unread. */
    two(s, SOCK_STREAM);
    write(s[0], "abc", 3);
    shutdown(s[1], SHUT_WR);
    printf("half:");
    bits(s[0]);
    receive(s[0]);
    receive(s[0]);
    close(s[1]);
    report(" closed", s[0]);

    two(s, SOCK_STREAM);
    shutdown(s[1], SHUT_RDWR);
    report("both ended", s[0]);
    close(s[1]);

    two(s, SOCK_SEQPACKET);
    write(s[0], "abc", 3);
    close(s[1]);
    report("seqpacket", s[0]);

    /* Closed by the last that has it. */
    int go[2];
    pipe(go);
    two(s, SOCK_STREAM);
    write(s[0], "abc", 3);
    pid_t c = fork();
    if (c == 0) {
        close(s[0]);
        close(go[1]);
        read(go[0], b, 1);
        _exit(0);
    }
    close(s[1]);
    close(go[0]);
    n = recv(s[0], b, sizeof b, MSG_DONTWAIT);
    printf("fork: %s\n", (int)n < 0 ? name(errno) : "?");
    close(go[1]);
    waitpid(c, NULL, 0);
    report("child ended", s[0]);

    two(s, SOCK_STREAM);
    write(s[0], "abc", 3);
    c = fork();
    if (c == 0) {
        close(s[0]);
        for (;;) pause();
    }
    close(s[1]);
    kill(c, SIGKILL);
    waitpid(c, NULL, 0);
    report("child killed", s[0]);

    /* One reads the error, and it is gone for whoever shares the socket. */
    two(s, SOCK_STREAM);
    write(s[0], "abc", 3);
    close(s[1]);
    c = fork();
    if (c == 0) {
        printf("shared:");
        receive(s[0]);
        _exit(0);
    }
    waitpid(c, NULL, 0);
    receive(s[0]);
    printf("\n");
    close(s[0]);

    struct sockaddr_un a;
    int l = listener(&a, path);
    int k = socket(AF_UNIX, SOCK_STREAM, 0);
    if (connect(k, (void *)&a, sizeof a)) perror("connect");
    int t = accept(l, NULL, NULL);
    write(k, "abc", 3);
    close(t);
    report("accepted", k);

    k = socket(AF_UNIX, SOCK_STREAM, 0);
    if (connect(k, (void *)&a, sizeof a)) perror("connect");
    close(l);
    report("never accepted", k);
    unlink(path);
    return 0;
}
