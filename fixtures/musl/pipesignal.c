// A write that waits for room in a pipe, and a signal: it ends the wait each time, and the write says
// how much of it is in the pipe or was read.
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define CAPACITY 65536
#define READ 100000

static volatile sig_atomic_t count;
static unsigned char sent[200000], got[400000];

static void handler(int s) {
    (void)s;
    count++;
}

int main(void) {
    alarm(100);
    struct sigaction a;
    memset(&a, 0, sizeof a);
    a.sa_handler = handler;
    sigaction(SIGUSR1, &a, 0);
    sigaction(SIGALRM, &a, 0);
    for (int i = 0; i < (int)sizeof sent; i++)
        sent[i] = i * 2654435761u >> 24;

    // The reader takes a part, and then the signal comes.
    int p[2], go[2];
    pipe(p);
    pipe(go);
    pid_t writer = getpid();
    if (fork() == 0) {
        close(p[1]);
        int n, have = 0, same = 1;
        while (have < READ && (n = read(p[0], got + have, READ - have)) > 0)
            have += n;
        usleep(100000);
        kill(writer, SIGUSR1);
        char c;
        read(go[0], &c, 1);
        while ((n = read(p[0], got + have, sizeof got - have)) > 0)
            have += n;
        for (int i = 0; i < have && i < (int)sizeof sent; i++)
            same &= got[i] == sent[i];
        printf("read %d same %d\n", have, same);
        fflush(stdout);
        _exit(0);
    }
    close(p[0]);
    long n = write(p[1], sent, sizeof sent);
    printf("wrote %ld\n", n);
    fflush(stdout);
    write(go[1], "x", 1);
    close(p[1]);
    wait(0);

    // Alarms while a write waits in a full pipe that nobody reads.
    int ended = 0;
    for (int i = 0; i < 20; i++) {
        pipe(p);
        count = 0;
        ualarm(20000, 20000);
        while (write(p[1], sent, CAPACITY) > 0)
            ;
        ended += errno == EINTR && count > 0;
        ualarm(0, 0);
        close(p[0]);
        close(p[1]);
    }
    printf("ended %d of 20\n", ended);
    return 0;
}
