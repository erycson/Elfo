/* linkat(fd, "", ..., AT_EMPTY_PATH) without CAP_DAC_READ_SEARCH, as Linux 6.10 and later: only
 * the credentials that opened the descriptor may name its file.
 * linkcred DIR: a directory it may write in.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/capability.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;

/* Names the file of `fd`; `want` is the errno, 0 for success. */
static void names(int fd, int want, int line) {
    int r = linkat(fd, "", AT_FDCWD, "name", AT_EMPTY_PATH);
    int got = r ? errno : 0;
    if (got != want) {
        printf("line %d: %s, not %s\n", line, got ? strerror(got) : "success",
               want ? strerror(want) : "success");
        bad = 1;
    }
    unlink("name");
}
#define NAMES(fd, want) names(fd, want, __LINE__)

static void wait_for(pid_t child) {
    int status = -1;
    if (child < 0 || waitpid(child, &status, 0) != child || status)
        bad = 1;
}

int main(int c, char **v) {
    /* Run again by execve: the descriptor was opened by the program before. */
    if (c == 3) {
        NAMES(atoi(v[2]), ENOENT);
        return bad;
    }
    if (c != 2 || chdir(v[1]))
        return 2;
    int fd = open("file", O_WRONLY | O_CREAT, 0644);
    int path = open("file", O_PATH);
    if (fd < 0 || path < 0)
        return 2;
    int copy = dup(fd);
    NAMES(fd, 0);
    NAMES(path, 0);
    NAMES(copy, 0);

    /* A child has credentials of its own, but what it opens itself is its own. */
    pid_t child = fork();
    if (child == 0) {
        NAMES(fd, ENOENT);
        NAMES(path, ENOENT);
        int mine = open("file", O_RDONLY);
        NAMES(mine, 0);
        _exit(bad);
    }
    wait_for(child);

    child = fork();
    if (child == 0) {
        int mine = open("file", O_RDONLY);
        char n[16];
        snprintf(n, sizeof n, "%d", mine);
        execl("/proc/self/exe", "linkcred", "again", n, (char *)0);
        _exit(1);
    }
    wait_for(child);

    /* With the capability, any descriptor. */
    struct __user_cap_header_struct h = {_LINUX_CAPABILITY_VERSION_3, 0};
    struct __user_cap_data_struct d[2] = {0};
    if (syscall(SYS_capget, &h, d))
        return 2;
    int may = d[0].permitted >> 2 & 1;

    /* The same ids set again are new credentials. */
    if (setuid(getuid()))
        bad = 1;
    NAMES(fd, may ? 0 : ENOENT);
    int after = open("file", O_PATH);
    NAMES(after, 0);
    unlink("file");
    puts(bad ? "linkcred failed" : may ? "linkcred ok with the capability" : "linkcred ok");
    return bad;
}
