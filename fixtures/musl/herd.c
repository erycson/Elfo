// Processes that accept on one listener, each connection waking them all: those that lose the race
// for it get EAGAIN, and none of them breaks. `php -S` with PHP_CLI_SERVER_WORKERS does this.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

enum { SERVERS = 5, CLIENTS = 4, ROUNDS = 1000 };

static void serve(int l) {
    for (;;) {
        struct pollfd p = {.fd = l, .events = POLLIN};
        poll(&p, 1, -1);
        // Memory in use while the others accept: a write in the wrong place shows here.
        unsigned char *m = malloc(4096);
        for (int i = 0; i < 4096; i++)
            m[i] = i;
        struct sockaddr_in a;
        socklen_t n = sizeof a;
        int c = accept(l, (void *)&a, &n);
        if (c < 0 && errno != EAGAIN)
            _exit(10);
        if (c >= 0 && (n != sizeof a || a.sin_family != AF_INET))
            _exit(11);
        for (int i = 0; i < 4096; i++)
            if (m[i] != (unsigned char)i)
                _exit(12);
        free(m);
        if (c < 0)
            continue;
        char b;
        if (read(c, &b, 1) == 1)
            write(c, &b, 1);
        close(c);
    }
}

static int ask(struct sockaddr_in *a) {
    int bad = 0;
    for (int i = 0; i < ROUNDS; i++) {
        int s = socket(AF_INET, SOCK_STREAM, 0);
        struct timeval t = {.tv_sec = 5};
        setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &t, sizeof t);
        char b = 'x';
        if (connect(s, (void *)a, sizeof *a) || write(s, &b, 1) != 1 || read(s, &b, 1) != 1)
            bad++;
        close(s);
        if (bad > 3)
            break;
    }
    return bad;
}

int main(void) {
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t n = sizeof a;
    if (bind(l, (void *)&a, n) || listen(l, 128) || getsockname(l, (void *)&a, &n))
        return 1;
    fcntl(l, F_SETFL, O_NONBLOCK);
    pid_t servers[SERVERS], clients[CLIENTS];
    for (int i = 0; i < SERVERS; i++)
        if ((servers[i] = fork()) == 0)
            serve(l);
    for (int i = 0; i < CLIENTS; i++)
        if ((clients[i] = fork()) == 0)
            _exit(ask(&a));
    int unanswered = 0, died = 0, status;
    for (int i = 0; i < CLIENTS; i++) {
        waitpid(clients[i], &status, 0);
        unanswered += WIFEXITED(status) ? WEXITSTATUS(status) : 100;
    }
    for (int i = 0; i < SERVERS; i++) {
        if (waitpid(servers[i], &status, WNOHANG) != 0) {
            printf("server %d: status %#x\n", i, status);
            died++;
            continue;
        }
        kill(servers[i], SIGKILL);
        waitpid(servers[i], &status, 0);
    }
    printf("unanswered %d, died %d\n", unanswered, died);
    return 0;
}
