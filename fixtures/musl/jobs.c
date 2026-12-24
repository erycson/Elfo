/* Children waited for as make does, with many others in between.
 *   jobs old:      children that outlive thousands of newer ids are still found and reaped.
 *   jobs job:      the same for the wait of GNU make 4.3, which only looks after a SIGCHLD.
 *   jobs make S:   make's job server for S seconds: jobs of a few processes, many ending together.
 *   jobs last S:   for S seconds, parents that end as soon as they are told of their last child,
 *                  with files of the temp FS open.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define IDS 4096 /* what the loader remembers of the processes that ended */
#define SLOTS 8

extern char **environ;

static void fail(const char *what) {
    printf("%s: %s\n", what, strerror(errno));
    exit(1);
}

static void check(int ok, const char *what) {
    if (ok) return;
    printf("wrong: %s\n", what);
    exit(1);
}

static void on_child(int s) { (void)s; }

/* SIGCHLD blocked but for the waits, as GNU make 4.3 has it. */
static void catch_children(void) {
    struct sigaction a = {.sa_handler = on_child, .sa_flags = SA_RESTART};
    sigaction(SIGCHLD, &a, NULL);
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGCHLD);
    sigprocmask(SIG_BLOCK, &s, NULL);
}

static void *nothing(void *x) { return x; }

/* Takes more ids than are remembered: threads take them too, and cost less. */
static void many_ids(void) {
    for (int i = 0; i < IDS - 6; i++) {
        pthread_t t;
        if (pthread_create(&t, NULL, nothing, NULL)) fail("pthread_create");
        pthread_join(t, NULL);
    }
    for (int i = 0; i < 12; i++) {
        pid_t p = fork();
        if (p < 0) fail("fork");
        if (!p) _exit(1);
        if (waitpid(p, NULL, 0) != p) fail("waitpid of a new child");
    }
}

/* A child that ends with `code` when `go` is closed, if its parent is still the same to it. */
static pid_t child(int go[2], int other, int code) {
    pid_t me = getpid(), p = fork();
    if (p < 0) fail("fork");
    if (p) return p;
    char c;
    close(go[1]);
    close(other);
    while (read(go[0], &c, 1) < 0) {
    }
    _exit(getppid() == me ? code : 99);
}

static void old(void) {
    enum { WAITPID, MAKE, PIDFD, INFO, ZOMBIE, KILLED, ALL };
    int go[2], early[2], s, fds[ALL];
    pid_t p[ALL];
    catch_children();
    if (pipe(go) || pipe(early)) fail("pipe");
    for (int i = 0; i < ALL; i++) {
        p[i] = child(i == ZOMBIE ? early : go, i == ZOMBIE ? go[1] : early[1], 10 + i);
        if (i == PIDFD && (fds[i] = syscall(SYS_pidfd_open, p[i], 0)) < 0) fail("pidfd_open");
    }
    close(early[1]);
    many_ids();

    for (int i = 0; i < ALL; i++) {
        char name[32];
        struct stat st;
        check(kill(p[i], 0) == 0, "kill finds an old child");
        snprintf(name, sizeof name, "/proc/%d", p[i]);
        check(i == ZOMBIE || stat(name, &st) == 0, "an old child is in /proc");
    }
    check(waitpid(p[WAITPID], &s, WNOHANG) == 0, "an old child is still a child");

    /* One that ended before the others were born. */
    check(waitpid(p[ZOMBIE], &s, 0) == p[ZOMBIE] && WEXITSTATUS(s) == 10 + ZOMBIE, "zombie");
    check(kill(p[KILLED], SIGKILL) == 0, "kill");
    check(waitpid(p[KILLED], &s, 0) == p[KILLED] && WTERMSIG(s) == SIGKILL, "killed");

    /* The signals of the children so far are not those of the next ones. */
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGCHLD);
    struct timespec none = {0, 200000000};
    while (sigtimedwait(&set, NULL, &none) > 0) {
    }
    close(go[1]);
    check(waitpid(p[WAITPID], &s, 0) == p[WAITPID] && WEXITSTATUS(s) == 10, "waitpid");
    siginfo_t info;
    memset(&info, 0, sizeof info);
    check(waitid((idtype_t)3, fds[PIDFD], &info, WEXITED) == 0 && info.si_pid == p[PIDFD], "pidfd");
    memset(&info, 0, sizeof info);
    check(waitid(P_PID, p[INFO], &info, WEXITED) == 0 && info.si_pid == p[INFO], "waitid");
    check(waitpid(-1, &s, 0) == p[MAKE] && WEXITSTATUS(s) == 10 + MAKE, "wait for any");
    check(waitpid(-1, &s, 0) == -1 && errno == ECHILD, "none is left");
    printf("old ok\n");
}

/* The wait of make for a free slot or the end of a job. An old child ends after thousands of
 * others: SIGCHLD ends the wait, and the look that follows has to find the child. */
static void old_job(void) {
    int go[2], tokens[2], s;
    if (pipe(go) || pipe(tokens)) fail("pipe");
    pid_t p = child(go, -1, 7), got;
    catch_children();
    many_ids();
    close(go[1]);
    sigset_t none;
    sigemptyset(&none);
    while (!(got = waitpid(-1, &s, WNOHANG))) {
        fd_set r;
        FD_ZERO(&r);
        FD_SET(tokens[0], &r);
        if (pselect(tokens[0] + 1, &r, NULL, NULL, NULL, &none) >= 0 || errno != EINTR)
            fail("pselect");
    }
    check(got == p && WEXITSTATUS(s) == 7, "the job");
    printf("job ok\n");
}

/* What a libtool line does: short processes one after the other, one of which may fail. */
static void job(int n) {
    signal(SIGCHLD, SIG_DFL);
    sigset_t none;
    sigemptyset(&none);
    sigprocmask(SIG_SETMASK, &none, NULL);
    mkdir("/tmp/libs", 0755);
    for (int i = 0; i < 1 + n % 3; i++) {
        int s;
        pid_t p;
        if (n % 2) {
            char *args[] = {"/proc/self/exe", "end", NULL};
            if (posix_spawn(&p, "/proc/self/exe", NULL, NULL, args, environ)) _exit(90);
        } else {
            p = vfork();
            if (!p) _exit(3);
        }
        if (p < 0 || waitpid(p, &s, 0) != p || WEXITSTATUS(s) != 3) _exit(91);
    }
    rmdir("/tmp/libs");
    _exit(n % 50);
}

static void make(int seconds) {
    static pid_t pids[SLOTS + 1];
    static int codes[SLOTS + 1];
    int tokens[2], running = 0, n = 0, ended = 0;
    if (pipe2(tokens, O_CLOEXEC)) fail("pipe");
    fcntl(tokens[0], F_SETFL, O_NONBLOCK);
    for (int i = 0; i < SLOTS - 1; i++)
        if (write(tokens[1], "+", 1) != 1) fail("write");
    catch_children();
    sigset_t none;
    sigemptyset(&none);
    time_t end = time(NULL) + seconds;
    for (;;) {
        int more = time(NULL) < end, s, k;
        pid_t p;
        /* Now and then the blocking wait, as when make has nothing more to start. */
        while (running && (p = waitpid(-1, &s, more && n % 64 ? WNOHANG : 0)) != 0) {
            if (p < 0) fail("waitpid");
            for (k = 0; k <= SLOTS && pids[k] != p; k++) {
            }
            check(k <= SLOTS, "a child that is mine");
            check(WIFEXITED(s) && WEXITSTATUS(s) == codes[k], "its code");
            pids[k] = 0;
            ended++;
            if (--running && write(tokens[1], "+", 1) != 1) fail("write");
        }
        if (!more && !running) break;
        if (!more) continue;
        if (running) {
            char c;
            fd_set r;
            FD_ZERO(&r);
            FD_SET(tokens[0], &r);
            if (pselect(tokens[0] + 1, &r, NULL, NULL, NULL, &none) < 0) {
                if (errno == EINTR) continue;
                fail("pselect");
            }
            if (read(tokens[0], &c, 1) != 1) {
                if (errno == EAGAIN) continue;
                fail("read");
            }
        }
        if (!(p = fork())) job(n);
        if (p < 0) fail("fork");
        for (k = 0; pids[k]; k++) {
        }
        pids[k] = p;
        codes[k] = n++ % 50;
        running++;
    }
    check(ended == n, "all the jobs");
    fprintf(stderr, "%d jobs\n", n);
    printf("make ok\n");
}

/* What a shell or a compiler driver does: opens files, runs a program and ends with it. */
static void parent(int i, int n) {
    int fds[6];
    for (int k = 0; k < 6; k++) {
        char name[64];
        snprintf(name, sizeof name, "/tmp/%d-%d-%d", i, n, k);
        if ((fds[k] = open(name, O_CREAT | O_RDWR, 0600)) < 0) _exit(90);
        if (k % 2) unlink(name);
    }
    pid_t p = fork();
    if (!p) {
        for (int k = 0; k < 6; k += 2) {
            char name[64];
            snprintf(name, sizeof name, "/tmp/%d-%d-%d", i, n, k);
            unlink(name);
        }
        _exit(4);
    }
    int s;
    if (p < 0 || waitpid(p, &s, 0) != p) _exit(91);
    _exit(WEXITSTATUS(s));
}

static void last(int seconds) {
    time_t end = time(NULL) + seconds;
    for (int i = 0; i < SLOTS; i++) {
        if (fork()) continue;
        for (int n = 0; time(NULL) < end; n++) {
            int s;
            pid_t p = fork();
            if (!p) parent(i, n);
            if (p < 0 || waitpid(p, &s, 0) != p) _exit(1);
            if (!WIFEXITED(s) || WEXITSTATUS(s) != 4) {
                printf("parent %d of %d: status %x\n", n, i, s);
                _exit(1);
            }
        }
        _exit(0);
    }
    for (int i = 0; i < SLOTS; i++) {
        int s;
        if (wait(&s) < 0) fail("wait");
        check(s == 0, "a parent");
    }
    printf("last ok\n");
}

int main(int argc, char **argv) {
    const char *what = argc > 1 ? argv[1] : "";
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (!strcmp(what, "end")) return 3;
    if (!strcmp(what, "old")) {
        old();
    } else if (!strcmp(what, "job")) {
        old_job();
    } else if (!strcmp(what, "make") && argc > 2) {
        make(atoi(argv[2]));
    } else if (!strcmp(what, "last") && argc > 2) {
        last(atoi(argv[2]));
    } else {
        return 2;
    }
    return 0;
}
