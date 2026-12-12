// Non-blocking connect in a child process, after the parent has used one.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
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

// Connects without blocking and waits for completion via poll; returns SO_ERROR (or a negative value if there was none).
static int try_connect(struct sockaddr_in *a, int *was_in_progress) {
    int c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    int r = connect(c, (void *)a, sizeof *a);
    *was_in_progress = r == -1 && errno == EINPROGRESS;
    if (r == -1 && errno != EINPROGRESS) return -1;
    struct pollfd p = {.fd = c, .events = POLLOUT};
    if (poll(&p, 1, 3000) != 1) return -2;
    int e = -3;
    socklen_t l = sizeof e;
    getsockopt(c, SOL_SOCKET, SO_ERROR, &e, &l);
    // Already connected: a second connect says EISCONN.
    int again = connect(c, (void *)a, sizeof *a);
    if (e == 0 && !(again == -1 && errno == EISCONN)) e = -4;
    char b[4];
    struct pollfd q = {.fd = c, .events = POLLIN};
    if (e == 0 && (poll(&q, 1, 3000) != 1 || recv(c, b, 3, 0) != 3)) e = -5;
    close(c);
    return e;
}

int main(void) {
    struct sockaddr_in a = {0};
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int l = socket(AF_INET, SOCK_STREAM, 0);
    bind(l, (void *)&a, sizeof a);
    listen(l, 16);
    socklen_t n = sizeof a;
    getsockname(l, (void *)&a, &n);
    // Accepts connections and answers "ok\n" to each one, in a separate process.
    pid_t srv = fork();
    if (srv == 0) {
        for (;;) {
            int c = accept(l, 0, 0);
            if (c < 0) _exit(0);
            send(c, "ok\n", 3, 0);
            close(c);
        }
    }
    int in_progress;
    check("parent", try_connect(&a, &in_progress) == 0);
    pid_t f = fork();
    if (f == 0) {
        int ok = try_connect(&a, &in_progress) == 0;
        int ok2 = try_connect(&a, &in_progress) == 0;
        _exit(ok && ok2 ? 0 : 1);
    }
    int s = 0;
    waitpid(f, &s, 0);
    check("child", s == 0);
    // Refusal: a closed port returns ECONNREFUSED through SO_ERROR.
    struct sockaddr_in z = a;
    int t = socket(AF_INET, SOCK_STREAM, 0);
    bind(t, (void *)&(struct sockaddr_in){.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)}, sizeof z);
    socklen_t zl = sizeof z;
    getsockname(t, (void *)&z, &zl);
    close(t);
    int e = try_connect(&z, &in_progress);
    check("refused", e == ECONNREFUSED);
    kill(srv, 9);
    printf("end %d\n", errors);
    return errors != 0;
}
