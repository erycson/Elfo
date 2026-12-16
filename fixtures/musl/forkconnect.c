// A non-blocking connect still pending at `fork`: the child sees it end, as the parent would.
// The address answers nothing, so it ends in an error after a while.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static long seconds(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec;
}

// Forks with the connect pending; the child ends at once, closing its copy of the socket.
static void leave(int s, int close_first) {
    pid_t pid = fork();
    if (pid == 0) {
        if (close_first)
            close(s);
        _exit(0);
    }
    waitpid(pid, 0, 0);
}

int main(void) {
    int s = socket(AF_INET, SOCK_STREAM, 0);
    fcntl(s, F_SETFL, O_NONBLOCK);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(9)};
    inet_pton(AF_INET, "10.255.255.1", &a.sin_addr);
    if (connect(s, (void *)&a, sizeof a) == 0 || errno != EINPROGRESS) {
        puts("not pending");
        return 0;
    }
    long start = seconds();
    leave(s, 1);
    leave(s, 0);
    pid_t pid = fork();
    if (pid == 0) {
        struct pollfd p = {.fd = s, .events = POLLOUT};
        int n = poll(&p, 1, 60000);
        int error = 0;
        socklen_t len = sizeof error;
        getsockopt(s, SOL_SOCKET, SO_ERROR, &error, &len);
        printf("child: ready %d error %s\n", n, error ? "yes" : "no");
        fflush(stdout);
        _exit(!(n == 1 && error));
    }
    int status = 1;
    waitpid(pid, &status, 0);
    // The poll above takes a few seconds; a child stuck in `close` takes a minute or more.
    puts(status ? "failed" : seconds() - start > 30 ? "slow" : "ok");
    return 0;
}
