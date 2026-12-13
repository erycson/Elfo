/* A local connect with signals firing all the time: it must not return EINTR, and the server
   must get exactly what the client sent. */
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

#define ROUNDS 300
static const char MSG[] = "0123456789abcdefghijklmnopqrstuvwxyz-startup";

static void tick(int s) { (void)s; }

int main(void) {
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    strcpy(a.sun_path, "/unixintr.sock");
    unlink(a.sun_path);
    int l = socket(AF_UNIX, SOCK_STREAM, 0);
    if (bind(l, (void *)&a, sizeof a) || listen(l, 64))
        return perror("listen"), 1;
    if (fork() == 0) {
        int bad = 0;
        /* A server gets signals too (SIGCHLD): with SA_RESTART, accept goes on unharmed. */
        struct sigaction sa = {.sa_handler = tick, .sa_flags = SA_RESTART};
        sigaction(SIGALRM, &sa, 0);
        struct itimerval it = {{0, 700}, {0, 700}};
        setitimer(ITIMER_REAL, &it, 0);
        for (int i = 0; i < ROUNDS; i++) {
            int c = accept(l, 0, 0);
            char b[sizeof MSG] = {0};
            size_t got = 0;
            ssize_t n;
            while (got < sizeof MSG && (n = read(c, b + got, sizeof MSG - got)) > 0)
                got += (size_t)n;
            bad += got != sizeof MSG || memcmp(b, MSG, sizeof MSG);
            close(c);
        }
        printf("bad=%d\n", bad);
        return 0;
    }
    struct sigaction sa = {.sa_handler = tick};
    sigaction(SIGALRM, &sa, 0);
    struct itimerval it = {{0, 2000}, {0, 2000}};
    setitimer(ITIMER_REAL, &it, 0);
    int interrupted = 0;
    for (int i = 0; i < ROUNDS; i++) {
        int c = socket(AF_UNIX, SOCK_STREAM, 0);
        if (connect(c, (void *)&a, sizeof a)) {
            if (errno != EINTR)
                return perror("connect"), 1;
            interrupted++; /* like libpq: carry on as if it were in progress */
        }
        while (write(c, MSG, sizeof MSG) < 0 && errno == EINTR)
            ;
        close(c);
    }
    memset(&it, 0, sizeof it);
    setitimer(ITIMER_REAL, &it, 0);
    while (wait(0) < 0 && errno == EINTR)
        ;
    printf("eintr=%d\n", interrupted);
    return 0;
}
