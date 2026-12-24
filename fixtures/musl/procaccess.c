// The ptrace access check on /proc/<pid> of another process (fs/proc, PTRACE_MODE_READ_FSCREDS).
// Without arguments, as root without CAP_SYS_PTRACE (the default of a container).
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int failed;

#define OK(x) check((x) >= 0, __LINE__, #x)
#define ERR(e, x) check((errno = 0, (x) < 0) && errno == (e), __LINE__, #x)

static void check(int ok, int line, const char *what) {
    if (!ok) {
        printf("line %d: %s (errno %d, uid %d)\n", line, what, errno, getuid());
        failed = 1;
    }
}

static char path[64];
static const char *of(pid_t pid, const char *name) {
    snprintf(path, sizeof path, "/proc/%d/%s", pid, name);
    return path;
}

static int opened(const char *p) {
    int fd = open(p, O_RDONLY);
    if (fd >= 0)
        close(fd);
    return fd;
}

static int listed(const char *p) {
    DIR *d = opendir(p);
    if (d)
        closedir(d);
    return d ? 0 : -1;
}

static void denied(pid_t pid, int may_list) {
    char buf[256];
    struct stat s;
    const char *links[] = {"exe", "cwd", "root"};
    for (int i = 0; i < 3; i++) {
        ERR(EACCES, readlink(of(pid, links[i]), buf, sizeof buf));
        ERR(EACCES, stat(of(pid, links[i]), &s));
        OK(lstat(of(pid, links[i]), &s));
    }
    ERR(EACCES, opened(of(pid, "exe")));
    ERR(EACCES, stat(of(pid, "cwd/."), &s));
    ERR(EACCES, readlink(of(pid, "fd/0"), buf, sizeof buf));
    ERR(EACCES, opened(of(pid, "environ")));
    if (may_list)
        OK(listed(of(pid, "fd")));
    else
        ERR(EACCES, listed(of(pid, "fd")));
    // What anyone reads.
    OK(opened(of(pid, "status")));
    OK(opened(of(pid, "cmdline")));
}

static void allowed(pid_t pid) {
    char buf[256];
    struct stat s;
    OK(readlink(of(pid, "exe"), buf, sizeof buf));
    OK(readlink(of(pid, "cwd"), buf, sizeof buf));
    OK(readlink(of(pid, "root"), buf, sizeof buf));
    OK(stat(of(pid, "cwd"), &s));
    OK(opened(of(pid, "environ")));
    OK(listed(of(pid, "fd")));
}

// A process of `user` that waits until `release` closes; execve makes it dumpable again.
static pid_t target(const char *self, uid_t user, int *release) {
    int ready[2], wait_on[2];
    char byte;
    if (pipe(ready) || pipe2(wait_on, O_CLOEXEC))
        exit(2);
    pid_t child = fork();
    if (child == 0) {
        dup2(wait_on[0], 0);
        dup2(ready[1], 1);
        close(wait_on[1]);
        if (setgid(user) || setuid(user))
            _exit(2);
        execl(self, self, "target", (char *)0);
        _exit(2);
    }
    close(ready[1]);
    close(wait_on[0]);
    OK(read(ready[0], &byte, 1) == 1 ? 0 : -1);
    close(ready[0]);
    *release = wait_on[1];
    return child;
}

static void as(uid_t user, pid_t pid, int same) {
    fflush(stdout);
    pid_t child = fork();
    if (child == 0) {
        OK(setgid(user));
        OK(setuid(user));
        if (same)
            allowed(pid);
        else
            denied(pid, 0);
        fflush(stdout);
        _exit(failed);
    }
    int status;
    OK(waitpid(child, &status, 0));
    failed |= !WIFEXITED(status) || WEXITSTATUS(status);
}

int main(int argc, char **argv) {
    char byte;
    if (argc > 1) {
        if (write(1, "r", 1) != 1)
            return 2;
        return read(0, &byte, 1);
    }
    int release, mine;
    pid_t pid = target(argv[0], 1000, &release);
    as(1001, pid, 0);
    as(1000, pid, 1);
    // Root has no CAP_SYS_PTRACE here: only CAP_DAC_OVERRIDE, which lists the descriptors.
    denied(pid, 1);
    close(release);
    waitpid(pid, 0, 0);
    pid = target(argv[0], 0, &mine);
    allowed(pid);
    as(1000, pid, 0);
    close(mine);
    waitpid(pid, 0, 0);
    puts(failed ? "procaccess failed" : "procaccess ok");
    return failed;
}
