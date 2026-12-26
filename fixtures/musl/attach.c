// Who may look into another process: ptrace_may_access of Linux with Yama's ptrace_scope 1.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static int word = 77;
static int order[2], answer[2];

struct order {
    char what;
    unsigned long arg;
};

static long done(long r) { return r < 0 ? -errno : r; }

static long reach(pid_t pid) {
    int got = 0;
    struct iovec l = {&got, 4}, r = {&word, 4};
    return done(process_vm_readv(pid, &l, 1, &r, 1, 0));
}

static long opens(pid_t pid, const char *name) {
    char path[64], b[16];
    snprintf(path, sizeof path, "/proc/%d/%s", pid, name);
    int fd = open(path, O_RDONLY);
    if (fd < 0) return -errno;
    long r = strcmp(name, "fd") && strcmp(name, "fdinfo") ? read(fd, b, 1) : 1;
    close(fd);
    return r < 0 ? -errno : 1;
}

static long follows(pid_t pid, const char *name) {
    char path[64], b[256];
    snprintf(path, sizeof path, "/proc/%d/%s", pid, name);
    return readlink(path, b, sizeof b) < 0 ? -errno : 1;
}

static void owner(pid_t pid, const char *name) {
    char path[64];
    struct stat st;
    snprintf(path, sizeof path, "/proc/%d/%s", pid, name);
    if (lstat(path, &st)) printf(" %s %d", name, -errno);
    else printf(" %s %d:%d %o", name, st.st_uid, st.st_gid, st.st_mode & 07777);
}

static void look(const char *who, pid_t pid) {
    printf("%s: reach %ld environ %ld maps %ld io %ld auxv %ld fd %ld fdinfo %ld exe %ld cwd %ld "
           "status %ld cmdline %ld\n",
           who, reach(pid), opens(pid, "environ"), opens(pid, "maps"), opens(pid, "io"),
           opens(pid, "auxv"), opens(pid, "fd"), opens(pid, "fdinfo"), follows(pid, "exe"),
           follows(pid, "cwd"), opens(pid, "status"), opens(pid, "cmdline"));
    fflush(stdout);
}

static void owners(const char *who, pid_t pid) {
    printf("%s:", who);
    owner(pid, ".");
    owner(pid, "environ");
    owner(pid, "status");
    owner(pid, "comm");
    owner(pid, "fd");
    owner(pid, "exe");
    puts("");
    fflush(stdout);
}

static long tell(char what, unsigned long arg) {
    struct order o = {what, arg};
    long r = 0;
    if (write(order[1], &o, sizeof o) != sizeof o || read(answer[0], &r, sizeof r) != sizeof r) exit(9);
    return r;
}

static void target(void) {
    struct order o;
    while (read(order[0], &o, sizeof o) == sizeof o) {
        long r = 0;
        switch (o.what) {
        case 'd': r = done(prctl(PR_SET_DUMPABLE, o.arg)); break;
        case 't': r = done(prctl(PR_SET_PTRACER, o.arg)); break;
        case 'u': r = done(setgid(o.arg)) ?: done(setuid(o.arg)); break;
        case 'g': r = prctl(PR_GET_DUMPABLE); break;
        case 's': r = opens(getpid(), "fd") * 10 + opens(getpid(), "environ"); break;
        case 'f': {
            pid_t c = fork();
            if (!c) pause(), _exit(0);
            r = c;
        } break;
        case 'q': _exit(0);
        }
        if (write(answer[1], &r, sizeof r) != sizeof r) _exit(8);
    }
}

// Runs `f` as a sibling of the target, of user `uid`, and waits for it.
static void sibling(uid_t uid, const char *who, pid_t pid) {
    pid_t c = fork();
    if (!c) {
        if (uid && (setgid(uid) || setuid(uid))) _exit(7);
        look(who, pid);
        _exit(0);
    }
    waitpid(c, 0, 0);
}

int main(int argc, char **argv) {
    (void)argc, (void)argv;
    setvbuf(stdout, 0, _IOLBF, 0);
    pipe(order), pipe(answer);
    pid_t t = fork();
    if (!t) {
        target();
        _exit(0);
    }
    printf("dumpable %ld\n", tell('g', 0));
    owners("owners", t);
    look("parent", t);
    sibling(0, "sibling", t);
    printf("anyone %ld\n", tell('t', -1UL));
    sibling(0, "sibling", t);
    long child = tell('f', 0);
    sibling(0, "sibling to its child", child);
    kill(child, SIGKILL);
    printf("nobody %ld\n", tell('t', 0));
    sibling(0, "sibling", t);
    printf("no such %ld\n", tell('t', 999999));

    // Named: it and what descends from it.
    int go[2];
    pipe(go);
    pid_t named = fork();
    if (!named) {
        char b;
        if (read(go[0], &b, 1) != 1) _exit(6);
        look("named", t);
        sibling(0, "child of the named", t);
        _exit(0);
    }
    printf("named %ld\n", tell('t', named));
    fflush(stdout);
    sibling(0, "not named", t);
    write(go[1], "x", 1);
    waitpid(named, 0, 0);
    sibling(0, "after its end", t);

    printf("dumpable off %ld, 2 %ld\n", tell('d', 0), tell('d', 2));
    look("parent", t);
    owners("owners", t);
    printf("itself %ld\n", tell('s', 0));
    printf("dumpable on %ld\n", tell('d', 1));
    look("parent", t);

    printf("trace: attach %ld seize %ld nobody %ld cont %ld",
           done(syscall(SYS_ptrace, PTRACE_ATTACH, 1, 0, 0)),
           done(syscall(SYS_ptrace, PTRACE_SEIZE, t, 0, 0)),
           done(syscall(SYS_ptrace, PTRACE_ATTACH, 999999, 0, 0)),
           done(syscall(SYS_ptrace, PTRACE_CONT, t, 0, 0)));
    syscall(SYS_ptrace, PTRACE_INTERRUPT, t, 0, 0);
    waitpid(t, 0, 0);
    printf(" detach %ld\n", done(syscall(SYS_ptrace, PTRACE_DETACH, t, 0, 0)));

    // It took the ids of another user: also those of that user are kept out.
    printf("setuid %ld", tell('u', 1000));
    printf(" dumpable %ld\n", tell('g', 0));
    owners("owners", t);
    sibling(1000, "same user", t);
    printf("itself %ld\n", tell('s', 0));
    tell('d', 1);
    tell('t', -1UL);
    owners("owners", t);
    sibling(1000, "same user, dumpable", t);
    sibling(1001, "other user", t);
    fflush(stdout);
    struct order q = {'q', 0};
    write(order[1], &q, sizeof q);
    waitpid(t, 0, 0);
    return 0;
}
