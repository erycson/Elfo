// unshare: UTS and IPC become per-process; PID and network stay forbidden.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/msg.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

static int errors;
static void check(const char *name, int ok) {
    printf("%s %s", name, ok ? "ok" : "FAILED");
    if (!ok) printf(": %s", strerror(errno));
    printf("\n");
    fflush(stdout);
    errors += !ok;
}

static void read_host(char *dst, int n) {
    int fd = open("/proc/sys/kernel/hostname", O_RDONLY);
    int r = read(fd, dst, n - 1);
    close(fd);
    dst[r > 0 ? r : 0] = 0;
    if (r > 0 && dst[r - 1] == '\n') dst[r - 1] = 0;
}

int main(void) {
    struct utsname u;
    char h[80];
    check("uname", uname(&u) == 0 && !strcmp(u.sysname, "Linux"));
    check("sethostname", sethostname("shared", 6) == 0);
    uname(&u);
    read_host(h, sizeof h);
    check("hostname_uname_proc", !strcmp(u.nodename, "shared") && !strcmp(h, "shared"));
    check("host_long", sethostname("x", 100) == -1 && errno == EINVAL);
    check("domain", setdomainname("dom", 3) == 0 && (uname(&u), !strcmp(u.domainname, "dom")));

    // Without unshare, the child sees the name the parent changed later.
    int p[2];
    pipe(p);
    pid_t f = fork();
    if (f == 0) {
        char b;
        read(p[0], &b, 1);
        struct utsname v;
        uname(&v);
        _exit(!strcmp(v.nodename, "new") ? 0 : 1);
    }
    sethostname("new", 3);
    write(p[1], "x", 1);
    int st;
    waitpid(f, &st, 0);
    check("host_global", WIFEXITED(st) && WEXITSTATUS(st) == 0);

    // With CLONE_NEWUTS, the child changes only its own.
    f = fork();
    if (f == 0) {
        if (unshare(CLONE_NEWUTS) != 0) _exit(2);
        sethostname("isolated", 8);
        struct utsname v;
        uname(&v);
        _exit(!strcmp(v.nodename, "isolated") ? 0 : 1);
    }
    waitpid(f, &st, 0);
    check("uts_isolated", WIFEXITED(st) && WEXITSTATUS(st) == 0);
    uname(&u);
    check("uts_parent_same", !strcmp(u.nodename, "new"));

    // IPC: the parent's queue vanishes inside the new namespace, and what the child creates does not leak.
    int q = msgget(0x7777, IPC_CREAT | 0600);
    check("msgget", q >= 0);
    f = fork();
    if (f == 0) {
        if (unshare(CLONE_NEWIPC) != 0) _exit(2);
        if (msgget(0x7777, 0) != -1 || errno != ENOENT) _exit(3);
        int mine = msgget(0x7777, IPC_CREAT | IPC_EXCL | 0600);
        if (mine < 0) _exit(4);
        msgctl(mine, IPC_RMID, 0);
        msgctl(q, IPC_RMID, 0);
        _exit(errno == EINVAL ? 0 : 5);
    }
    waitpid(f, &st, 0);
    check("ipc_isolated", WIFEXITED(st) && WEXITSTATUS(st) == 0);
    check("ipc_parent_intact", msgctl(q, IPC_RMID, 0) == 0);

    check("newpid", unshare(CLONE_NEWPID) == -1 && errno == EPERM);
    check("newnet", unshare(CLONE_NEWNET) == -1 && errno == EPERM);
    check("invalid_flag", unshare(0x1) == -1 && errno == EINVAL);
    check("newns_ok", unshare(CLONE_NEWNS) == 0);
    printf("end %d\n", errors);
    return errors != 0;
}
