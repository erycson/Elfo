/* What a process that ended leaves behind, running or already a zombie, goes to pid 1, which hears of
 * its end and waits for it. To be run as pid 1.
 *   orphans         the cases
 *   orphans init    below docker-init, which reaps by itself
 *   orphans sub     the cases below a child subreaper, which is not pid 1
 *   orphans one     waits for one process that others left, as `exec` does */
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t heard;
static void on_child(int sig) { (void)sig; heard++; }

/* Who takes the orphans. */
static pid_t reaper = 1;

static void until_adopted(void) {
    for (int i = 0; i < 2000 && getppid() != reaper; i++) usleep(5000);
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

static pid_t zombie(int code) {
    pid_t c = fork();
    if (c == 0) {
        setsid();
        _exit(code);
    }
    siginfo_t i;
    waitid(P_PID, c, &i, WEXITED | WNOWAIT);
    return c;
}

/* Two processes, one below the other, killed at once, each with a zombie, and the lower one with
 * one that was killed itself and one that runs: all six are waited for here. */
static void family(void) {
    int *ready = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pid_t top = fork();
    if (top == 0) {
        setpgid(0, 0);
        zombie(21);
        if (fork() == 0) {
            zombie(22);
            pid_t k = fork();
            if (k == 0) for (;;) pause();
            kill(k, SIGKILL);
            siginfo_t i;
            waitid(P_PID, k, &i, WEXITED | WNOWAIT);
            if (fork() == 0) {
                setsid();
                *ready = 1;
                until_adopted();
                _exit(23);
            }
        }
        for (;;) pause();
    }
    while (!*ready) usleep(1000);
    kill(-top, SIGKILL);
    int st, killed = 0, n = 0, codes = 0;
    while (waitpid(-1, &st, 0) > 0) {
        n++;
        if (WIFSIGNALED(st)) killed += WTERMSIG(st) == SIGKILL;
        else codes = codes * 100 + WEXITSTATUS(st), codes = codes > 999999 ? -1 : codes;
    }
    int sum = codes / 10000 + codes / 100 % 100 + codes % 100;
    printf("family: %d waited, %d killed, codes add to %d, then %s\n", n, killed, sum,
           strerror(errno));
    munmap(ready, 4096);
}

static const char *slurp(pid_t pid, const char *name) {
    static char b[512];
    snprintf(b, sizeof b, "/proc/%d/%s", pid, name);
    FILE *f = fopen(b, "r");
    if (!f) return strerror(errno);
    size_t n = fread(b, 1, sizeof b - 1, f);
    b[n] = 0;
    fclose(f);
    return b;
}

static int listed(pid_t pid) {
    char name[16];
    snprintf(name, sizeof name, "%d", pid);
    int found = 0;
    DIR *d = opendir("/proc");
    for (struct dirent *e; (e = readdir(d));) found |= !strcmp(e->d_name, name);
    closedir(d);
    return found;
}

static int tasks(void) {
    FILE *f = fopen("/sys/fs/cgroup/pids.current", "r");
    int n = -1;
    if (f && fscanf(f, "%d", &n) == 1) fclose(f);
    return n;
}

/* A zombie in /proc, also after others were born and ended. */
static void show(const char *what, pid_t z) {
    for (int i = 0; i < 3; i++) {
        pid_t c = fork();
        if (c == 0) _exit(0);
        waitpid(c, 0, 0);
    }
    char name[32], state = 0, link[64];
    int pid = 0, ppid = 0, pgid = 0, sid = 0;
    sscanf(slurp(z, "stat"), "%d (%31[^)]) %c %d %d %d", &pid, name, &state, &ppid, &pgid, &sid);
    printf("%s: %d (%s) %c parent %d group %d session %d\n", what, pid == z, name, state,
           ppid == getpid(), pgid == z, sid == z);
    printf("%s: %d", what, strstr(slurp(z, "status"), "State:\tZ (zombie)\n") != 0);
    printf(" cmdline %zu", strlen(slurp(z, "cmdline")));
    snprintf(name, sizeof name, "/proc/%d/exe", z);
    printf(" exe %zd", readlink(name, link, sizeof link));
    printf(" listed %d kill %d group %d", listed(z), kill(z, 0), getpgid(z) == z);
    int before = tasks();
    waitpid(z, 0, 0);
    printf(", reaped: listed %d kill %d tasks %d\n", listed(z), kill(z, 0), tasks() - before);
}

enum { RUNNING, ZOMBIE, KILLED, BY_SIGNAL, BOTH_KILLED, ZOMBIE_OF_KILLED };

static void orphan(const char *what, int kind) {
    pid_t *last = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pid_t mid = fork();
    if (mid == 0) {
        setpgid(0, 0);
        if (kind == BOTH_KILLED && fork()) for (;;) pause();
        pid_t c = fork();
        if (c == 0) {
            setsid();
            if (kind == ZOMBIE || kind == ZOMBIE_OF_KILLED) _exit(42);
            *last = getpid();
            until_adopted();
            if (kind == BY_SIGNAL) kill(getpid(), SIGTERM);
            _exit(41);
        }
        if (kind == ZOMBIE || kind == ZOMBIE_OF_KILLED) {
            siginfo_t i;
            waitid(P_PID, c, &i, WEXITED | WNOWAIT);
            *last = c;
        }
        while (!*last) usleep(1000);
        if (kind >= KILLED && kind != BY_SIGNAL) for (;;) pause();
        _exit(7);
    }
    while (!*last) usleep(1000);
    if (kind >= KILLED && kind != BY_SIGNAL) kill(-mid, SIGKILL);
    int st = 0;
    pid_t got = waitpid(mid, &st, 0);
    printf("%s: child %d %s", what, got == mid, how(st));
    got = waitpid(-1, &st, 0);
    /* The one between the two that were killed, too: before the orphan or, when it was the first
     * to end, after it. */
    while (kind == BOTH_KILLED) {
        int other;
        pid_t next = waitpid(-1, &other, 0);
        if (next <= 0) break;
        if (next == *last) got = next, st = other;
    }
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
    if (argc > 1 && !strcmp(argv[1], "sub")) {
        pid_t c = fork();
        if (c) {
            waitpid(c, &st, 0);
            return WEXITSTATUS(st);
        }
        reaper = getpid();
        prctl(PR_SET_CHILD_SUBREAPER, 1);
        argc = 1;
    }
    printf("reaper %d\n", reaper);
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
    orphan("zombie of killed", ZOMBIE_OF_KILLED);
    family();
    show("own", zombie(9));
    /* One that was another's, and whose parent was killed. */
    int fd[2];
    if (pipe(fd)) return 2;
    pid_t mid = fork(), z = 0;
    if (mid == 0) {
        z = zombie(8);
        if (write(fd[1], &z, sizeof z) != sizeof z) _exit(2);
        for (;;) pause();
    }
    if (read(fd[0], &z, sizeof z) != sizeof z) return 2;
    kill(mid, SIGKILL);
    waitpid(mid, 0, 0);
    show("taken", z);

    if (fork() == 0) {
        for (int i = 0; i < 300; i++) if (fork() == 0) _exit(1);
        _exit(0);
    }
    int n = 0;
    while (waitpid(-1, &st, 0) > 0) n++;
    printf("many: %d, then %s\n", n, strerror(errno));

    signal(SIGCHLD, on_child);
    /* All were waited for: nothing more is to be heard of them. */
    usleep(50000);
    if (heard) printf("late: %d\n", heard);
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
