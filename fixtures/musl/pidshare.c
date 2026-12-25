/* Orphans across the containers of one PID namespace.
 *   pidshare wait N     pid 1 of the namespace: waits for N processes, all left in other containers
 *   pidshare leave      first process of a container that joined it: leaves orphans while it runs
 *   pidshare end        leaves a running child and a zombie, and ends
 *   pidshare killed     the same, and stays to be killed
 *   pidshare pause      does nothing
 *   pidshare look       says what /proc and kill show of pid 1 and of itself */
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t heard;
static void on_child(int sig) { (void)sig; heard = 1; }

static const char *slurp(const char *path) {
    static char b[4096];
    int fd = open(path, O_RDONLY);
    if (fd < 0) return strerror(errno);
    ssize_t n = read(fd, b, sizeof b - 1);
    close(fd);
    if (n < 0) return strerror(errno);
    b[n] = 0;
    return b;
}

static int waiter(int n) {
    struct sigaction sa = {.sa_handler = on_child};
    sigaction(SIGCHLD, &sa, 0);
    puts("ready");
    while (n) {
        siginfo_t i = {0};
        if (waitid(P_ALL, 0, &i, WEXITED | WNOWAIT)) {
            heard = 0;
            usleep(5000);
            continue;
        }
        char path[64], state = 0;
        int ppid = 0;
        snprintf(path, sizeof path, "/proc/%d/stat", i.si_pid);
        sscanf(slurp(path), "%*d (%*[^)]) %c %d", &state, &ppid);
        for (int k = 0; k < 400 && !heard; k++) usleep(5000);
        int st = 0, ok = waitpid(i.si_pid, &st, 0) == i.si_pid && kill(i.si_pid, 0) < 0;
        printf("%s %d: %c parent %d, SIGCHLD %d, reaped %d\n", WIFSIGNALED(st) ? "signal" : "code",
               WIFSIGNALED(st) ? WTERMSIG(st) : WEXITSTATUS(st), state, ppid, heard, ok);
        n--;
    }
    int r = waitpid(-1, 0, WNOHANG);
    printf("then %d %s\n", r, r < 0 ? strerror(errno) : "");
    return 0;
}

static pid_t zombie(int code) {
    pid_t c = fork();
    if (c == 0) _exit(code);
    siginfo_t i;
    waitid(P_PID, c, &i, WEXITED | WNOWAIT);
    return c;
}

static void left(int code) {
    for (int i = 0; i < 2000 && getppid() != 1; i++) usleep(5000);
    printf("orphan %d: parent %d\n", code, getppid());
    _exit(code);
}

/* One orphan, whose parent ends or is killed. */
static void leave(int code, int dead, int killed) {
    int fd[2];
    if (pipe(fd)) exit(2);
    pid_t mid = fork();
    if (mid == 0) {
        pid_t c = dead ? zombie(code) : fork();
        if (c == 0) {
            if (write(fd[1], "x", 1) != 1) _exit(2);
            left(code);
        }
        if (dead && write(fd[1], "x", 1) != 1) _exit(2);
        if (killed) for (;;) pause();
        _exit(0);
    }
    char b;
    if (read(fd[0], &b, 1) != 1) exit(2);
    if (killed) kill(mid, SIGKILL);
    close(fd[1]);
    waitpid(mid, 0, 0);
    /* Until the orphan is gone. */
    while (read(fd[0], &b, 1) > 0) {}
    close(fd[0]);
    int r = waitpid(-1, 0, 0);
    printf("first: %d %s\n", r, strerror(errno));
}

static int look(void) {
    char path[64];
    static const char *files[] = {"stat", "status", "maps", "environ", "limits", "cgroup", "io"};
    for (size_t i = 0; i < sizeof files / sizeof *files; i++) {
        snprintf(path, sizeof path, "/proc/1/%s", files[i]);
        const char *s = slurp(path);
        printf("%s: %.24s\n", files[i], *s ? strtok((char *)s, "\n") : "(empty)");
    }
    char link[256] = {0};
    if (readlink("/proc/1/exe", link, 255) < 0) strcpy(link, strerror(errno));
    printf("exe: %s\n", link);
    DIR *d = opendir("/proc/1/fd");
    printf("fd: %s\n", d ? "opened" : strerror(errno));
    printf("kill 0: %d, parent %d, tasks %s", kill(1, 0), getppid(),
           slurp("/sys/fs/cgroup/pids.current"));
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    const char *what = argc > 1 ? argv[1] : "";
    if (!strcmp(what, "wait")) return waiter(atoi(argv[2]));
    if (!strcmp(what, "look")) return look();
    if (!strcmp(what, "pause")) for (;;) pause();
    if (!strcmp(what, "leave")) {
        leave(31, 0, 0);
        leave(32, 1, 0);
        leave(33, 0, 1);
        leave(34, 1, 1);
        return 0;
    }
    zombie(!strcmp(what, "end") ? 35 : 36);
    if (fork() == 0) for (;;) pause();
    if (!strcmp(what, "end")) return 5;
    puts("ready");
    for (;;) pause();
}
