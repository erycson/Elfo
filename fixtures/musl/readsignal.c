// A signal that arrives as a read of the standard input begins must interrupt it: the child sends
// one each time, after a delay that moves over the start of the read. One handled before the read
// began leaves it waiting, on Linux too, and is sent again; one whose handler has not run is lost.
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile int *handled, *ended;
static void count(int s) { (void)s; ++*handled; }

int main(int argc, char **argv) {
    int rounds = argc > 1 ? atoi(argv[1]) : 500;
    handled = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    ended = handled + 1;
    struct sigaction act = {.sa_handler = count}; // no SA_RESTART
    sigaction(SIGUSR1, &act, 0);
    int go[2];
    if (pipe(go)) return 1;
    pid_t child = fork();
    if (!child) {
        char c;
        volatile int spin;
        for (int i = 0; read(go[0], &c, 1) == 1; i++) {
            for (spin = 0; spin < i % 200 * 100; spin++);
            while (*ended == i) {
                int before = *handled;
                kill(getppid(), SIGUSR1);
                for (int ms = 0; *ended == i && (*handled == before || ms < 20); ms++) {
                    if (ms == 10000) {
                        printf("lost at %d\n", i);
                        fflush(stdout);
                        kill(getppid(), SIGKILL);
                        _exit(1);
                    }
                    usleep(ms ? 1000 : 0);
                }
            }
        }
        _exit(0);
    }
    for (int i = 0; i < rounds; i++) {
        char c;
        if (write(go[1], "x", 1) != 1) return 1;
        if (read(0, &c, 1) != -1 || errno != EINTR) {
            puts("not interrupted");
            return 1;
        }
        ++*ended;
    }
    close(go[1]);
    printf("%d ended\n", *ended);
    kill(child, SIGKILL);
    waitpid(child, 0, 0);
    return 0;
}
