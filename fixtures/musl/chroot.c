// chroot: the root changes, ".." and absolute links do not escape the jail, getcwd shows the inside path.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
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

static void write_file(const char *path, const char *text) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    write(fd, text, strlen(text));
    close(fd);
}

static int read_file(const char *path, char *b, int n) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) return -1;
    int r = read(fd, b, n - 1);
    close(fd);
    if (r >= 0) b[r] = 0;
    return r;
}

int main(int argc, char **argv) {
    char base[200], p[300], b[200];
    snprintf(base, sizeof base, "%s/jail", argc > 1 ? argv[1] : "/tmp");
    snprintf(p, sizeof p, "%s", base);
    mkdir(base, 0755);
    snprintf(p, sizeof p, "%s/inner", base);
    mkdir(p, 0755);
    snprintf(p, sizeof p, "%s/from_inside.txt", base);
    write_file(p, "inside");
    snprintf(p, sizeof p, "%s/inner/a.txt", base);
    write_file(p, "aa");
    // A file outside the jail, next to it.
    snprintf(p, sizeof p, "%s/../outside.txt", base);
    write_file(p, "outside");
    // Absolute link: inside the jail it points to the jail's root.
    snprintf(p, sizeof p, "%s/abs", base);
    symlink("/from_inside.txt", p);

    check("chroot", chroot(base) == 0);
    check("root_reads", read_file("/from_inside.txt", b, sizeof b) == 6 && !strcmp(b, "inside"));
    check("no_outside", read_file("/outside.txt", b, sizeof b) == -1 && errno == ENOENT);
    check("dotdot_clamps", read_file("/../outside.txt", b, sizeof b) == -1 && errno == ENOENT);
    check("dotdot_deep", read_file("/inner/../../from_inside.txt", b, sizeof b) == 6);
    check("absolute_link", read_file("/abs", b, sizeof b) == 6 && !strcmp(b, "inside"));
    char cwd[200];
    check("cwd_root", chdir("/") == 0 && getcwd(cwd, sizeof cwd) && !strcmp(cwd, "/"));
    check("chdir_inside", chdir("/inner") == 0 && getcwd(cwd, sizeof cwd) && !strcmp(cwd, "/inner"));
    check("relative", read_file("a.txt", b, sizeof b) == 2 && read_file("../from_inside.txt", b, sizeof b) == 6);
    check("cwd_climbs_to_root", chdir("../../..") == 0 && getcwd(cwd, sizeof cwd) && !strcmp(cwd, "/"));
    struct stat st;
    check("stat_root", stat("/", &st) == 0 && S_ISDIR(st.st_mode));
    check("readlink", readlink("/abs", b, sizeof b) == 16 && !memcmp(b, "/from_inside.txt", 16));
    check("create_inside", (write_file("/new.txt", "n"), read_file("/new.txt", b, sizeof b) == 1));
    // A child inherits the jail.
    pid_t f = fork();
    if (f == 0) _exit(read_file("/from_inside.txt", b, sizeof b) == 6 && read_file("/outside.txt", b, sizeof b) == -1 ? 0 : 1);
    int ws = 0;
    waitpid(f, &ws, 0);
    check("child_inherits", WIFEXITED(ws) && WEXITSTATUS(ws) == 0);
    check("nested_chroot", chroot("/inner") == 0 && read_file("/a.txt", b, sizeof b) == 2 && read_file("/from_inside.txt", b, sizeof b) == -1);
    printf("end %d\n", errors);
    return errors != 0;
}
