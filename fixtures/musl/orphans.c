/* What a process that ended leaves behind, running or already a zombie, goes to pid 1, which hears of
 * its end and waits for it. To be run as pid 1.
 *   orphans         the cases
 *   orphans init    below docker-init, which reaps by itself
 *   orphans one     waits for one process that others left, as `exec` does */
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t heard;
static void on_child(int sig) { (void)sig; heard++; }

static void until_adopted(void) {
    for (int i = 0; i < 2000 && getppid() != 1; i++) usleep(5000);
}

static int processes(void) {
    int n = 0;
    DIR *d = opendir("/proc");
    for (struct dirent *e; (e = readdir(d));) n += isdigit((unsigned char)e->d_name[0]) != 0;
    closedir(d);
    return n;
}

static const char *how(int st) {
    static char b[32];
    if (WIFSIGNALED(st)) snprintf(b, sizeof b, "signal %d", WTERMSIG(st));
    else snprintf(b, sizeof b, "code %d", WEXITSTATUS(st));
    return b;
}

enum { RUNNING, ZOMBIE, KILLED, BY_SIGNAL, BOTH_KILLED };

static void orphan(const char *what, int kind) {
    pid_t *last = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pid_t mid = fork();
    if (mid == 0) {
        setpgid(0, 0);
        if (kind == BOTH_KILLED && fork()) for (;;) pause();
        pid_t c = fork();
        if (c == 0) {
            setsid();
            if (kind == ZOMBIE) _exit(42);
            *last = getpid();
            until_adopted();
            if (kind == BY_SIGNAL) kill(getpid(), SIGTERM);
            _exit(41);
        }
        if (kind == ZOMBIE) {
            siginfo_t i;
            waitid(P_PID, c, &i, WEXITED | WNOWAIT);
            *last = c;
        }
        while (!*last) usleep(1000);
        if (kind == KILLED || kind == BOTH_KILLED) for (;;) pause();
        _exit(7);
    }
    while (!*last) usleep(1000);
    if (kind == KILLED || kind == BOTH_KILLED) kill(-mid, SIGKILL);
    int st = 0;
    pid_t got = waitpid(mid, &st, 0);
    printf("%s: child %d %s", what, got == mid, how(st));
    /* The one between the two that were killed, too, if it was handed on in time. */
    do got = waitpid(-1, &st, 0);
    while (kind == BOTH_KILLED && got > 0 && got != *last);
    if (got == *last) printf(", orphan %s", how(st));
    else printf(", waitpid=%d %s", got, got < 0 ? strerror(errno) : "");
    got = waitpid(-1, &st, WNOHANG);
    printf(", then %s\n", got < 0 && errno == ECHILD ? "ECHILD" : "more");
    munmap(last, 4096);
}

int main(int argc, char **argv) {
    int st = 0;
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc > 1 && !strcmp(argv[1], "one")) {
        while (waitpid(-1, &st, 0) < 0) usleep(10000);
        printf("one: %s\n", how(st));
        return 0;
    }
    printf("pid %d\n", getpid());
    if (argc > 1) {
        orphan("init", RUNNING);
        orphan("init", ZOMBIE);
        for (int i = 0; i < 400 && processes() > 2; i++) usleep(5000);
        printf("processes %d\n", processes());
        return 0;
    }
    orphan("running", RUNNING);
    orphan("zombie", ZOMBIE);
    orphan("killed", KILLED);
    orphan("by signal", BY_SIGNAL);
    orphan("both killed", BOTH_KILLED);

    if (fork() == 0) {
        for (int i = 0; i < 300; i++) if (fork() == 0) _exit(1);
        _exit(0);
    }
    int n = 0;
    while (waitpid(-1, &st, 0) > 0) n++;
    printf("many: %d, then %s\n", n, strerror(errno));

    signal(SIGCHLD, on_child);
    if (fork() == 0) {
        if (fork() == 0) { until_adopted(); usleep(200000); _exit(0); }
        _exit(0);
    }
    for (int i = 0; i < 2000 && heard < 2; i++) usleep(5000);
    printf("signals: %d\n", heard);
    while (waitpid(-1, &st, 0) > 0) {}

    signal(SIGCHLD, SIG_IGN);
    if (fork() == 0) {
        if (fork() == 0) { until_adopted(); usleep(100000); _exit(0); }
        _exit(0);
    }
    n = waitpid(-1, &st, 0);
    printf("ignored: %d %s\n", n, strerror(errno));
    printf("processes %d\n", processes());
    return 0;
}
