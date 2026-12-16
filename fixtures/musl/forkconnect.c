// A non-blocking connect still pending at `fork`: the child sees it end, as the parent would.
// The address answers nothing, so it ends in an error after a while.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void) {
    int s = socket(AF_INET, SOCK_STREAM, 0);
    fcntl(s, F_SETFL, O_NONBLOCK);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(9)};
    inet_pton(AF_INET, "10.255.255.1", &a.sin_addr);
    if (connect(s, (void *)&a, sizeof a) == 0 || errno != EINPROGRESS) {
        puts("not pending");
        return 0;
    }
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
    puts(status ? "failed" : "ok");
    return 0;
}
