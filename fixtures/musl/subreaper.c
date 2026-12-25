/* PR_SET_CHILD_SUBREAPER: what a child that ended leaves behind, running or already a zombie,
 * goes to the nearest subreaper above it, which hears of its end and waits for it. */
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

static void sleep_ms(int ms) { usleep(ms * 1000); }

static int child_of_flag(void) {
    int flag = -1;
    prctl(PR_GET_CHILD_SUBREAPER, &flag);
    return flag;
}

/* A child that forks and leaves at once: the grandchild reports who its parent became. */
static void orphan(const char *what, int grandchild_leaves_first) {
    int said[2];
    pipe(said);
    pid_t me = getpid();
    pid_t mid = fork();
    if (mid == 0) {
        pid_t deeper = fork();
        if (deeper == 0) {
            if (!grandchild_leaves_first) {
                pid_t was = getppid();
                for (int i = 0; i < 400 && getppid() == was; i++) sleep_ms(5);
            }
            pid_t now = getppid();
            int code = now == me ? 1 : now == 1 ? 2 : 3;
            _exit(40 + code);
        }
        write(said[1], &deeper, sizeof deeper);
        if (grandchild_leaves_first) sleep_ms(300);
        _exit(7);
    }
    pid_t deeper = 0;
    read(said[0], &deeper, sizeof deeper);
    int st = 0;
    pid_t got = waitpid(mid, &st, 0);
    printf("%s: child %d code %d\n", what, got == mid, WEXITSTATUS(st));
    got = waitpid(-1, &st, 0);
    if (got == deeper)
        printf("%s: waited the orphan, code %d\n", what, WEXITSTATUS(st));
    else
        printf("%s: waitpid=%d %s\n", what, (int)got, got < 0 ? strerror(errno) : "");
    close(said[0]);
    close(said[1]);
}

static volatile sig_atomic_t heard;
static void on_child(int sig) { (void)sig; heard++; }

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    /* The program is the first process here, which is where orphans go anyway: the subreaper is a
     * child of it, so that the two can be told apart. */
    pid_t reaper = fork();
    if (reaper != 0) {
        int st = 0;
        waitpid(reaper, &st, 0);
        return WEXITSTATUS(st);
    }
    printf("flag=%d\n", child_of_flag());
    printf("set=%d\n", prctl(PR_SET_CHILD_SUBREAPER, 1));
    printf("flag=%d\n", child_of_flag());
    pid_t c = fork();
    if (c == 0) _exit(child_of_flag());
    int st = 0;
    waitpid(c, &st, 0);
    printf("inherited=%d\n", WEXITSTATUS(st));

    orphan("running", 0);
    orphan("zombie", 1);

    /* A double fork, as a daemon does it, and a subreaper that only waits for the signal. */
    signal(SIGCHLD, on_child);
    if (fork() == 0) {
        if (fork() == 0) {
            sleep_ms(400);
            _exit(0);
        }
        _exit(0);
    }
    for (int i = 0; i < 800 && heard < 2; i++) sleep_ms(5);
    printf("signals=%d\n", heard >= 2);
    int n = 0;
    while (waitpid(-1, NULL, 0) > 0) n++;
    printf("daemon: reaped %d, then %s\n", n, errno == ECHILD ? "ECHILD" : strerror(errno));

    printf("unset=%d\n", prctl(PR_SET_CHILD_SUBREAPER, 0));
    orphan("off", 0);
    return 0;
}
