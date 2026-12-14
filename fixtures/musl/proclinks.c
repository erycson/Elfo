// /proc: entry types (DT_LNK) and /proc/self/exe always with the full path.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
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

static int type_in(const char *dir, const char *name) {
    DIR *d = opendir(dir);
    if (!d) return -1;
    struct dirent *e;
    int t = -1;
    while ((e = readdir(d)))
        if (!strcmp(e->d_name, name)) t = e->d_type;
    closedir(d);
    return t;
}

// Bytes read from an executable that starts as ELF, or -1.
static long elf_size(const char *path) {
    char buf[65536];
    int f = open(path, O_RDONLY);
    if (f < 0) return -1;
    long total = 0;
    ssize_t k = read(f, buf, sizeof buf);
    if (k < 4 || memcmp(buf, "\177ELF", 4)) return -1;
    for (; k > 0; k = read(f, buf, sizeof buf)) total += k;
    close(f);
    return total;
}

// A copy of this program made larger than the loader keeps in memory, run from there.
static int run_large(const char *exe) {
    static char zeros[1 << 20];
    char buf[65536];
    const char *big = "/tmp/proclinks-large";
    int in = open(exe, O_RDONLY), out = open(big, O_WRONLY | O_CREAT | O_TRUNC, 0755);
    ssize_t k;
    while ((k = read(in, buf, sizeof buf)) > 0)
        if (write(out, buf, k) != k) return -1;
    for (int i = 0; i < 6; i++)
        if (write(out, zeros, sizeof zeros) != sizeof zeros) return -1;
    close(in);
    close(out);
    pid_t pid = fork();
    if (pid == 0) {
        execl(big, big, "large", (char *)0);
        _exit(1);
    }
    int st = -1;
    return waitpid(pid, &st, 0) == pid && st == 0 ? 0 : -1;
}

int main(int argc, char **argv) {
    char exe[PATH_MAX];
    ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
    if (n < 0) n = 0;
    exe[n] = 0;
    if (argc > 1 && !strcmp(argv[1], "large")) {
        struct stat st;
        int ok = !strcmp(exe, "/tmp/proclinks-large") && stat("/proc/self/exe", &st) == 0 &&
                 st.st_size > 6 << 20 && elf_size("/proc/self/exe") == st.st_size;
        check("large_exe_readable", ok);
        return !ok;
    }
    if (argc > 1 && !strcmp(argv[1], "reexec")) {
        // Reached through a relative path: the link is still complete.
        check("exe_after_relative_exec", exe[0] == '/' && strstr(exe, "proclinks") && !strstr(exe, "./"));
        printf("end %d\n", errors);
        return errors != 0;
    }
    check("exe_absolute", exe[0] == '/' && strstr(exe, "proclinks") && !strstr(exe, "/./") && !strstr(exe, ".."));

    check("dt_proc_self", type_in("/proc", "self") == DT_LNK);
    check("dt_proc_mounts", type_in("/proc", "mounts") == DT_LNK);
    check("dt_proc_meminfo", type_in("/proc", "meminfo") == DT_REG);
    check("dt_self_exe", type_in("/proc/self", "exe") == DT_LNK);
    check("dt_self_cwd", type_in("/proc/self", "cwd") == DT_LNK);
    check("dt_self_root", type_in("/proc/self", "root") == DT_LNK);
    check("dt_self_fd", type_in("/proc/self", "fd") == DT_DIR);
    check("dt_self_status", type_in("/proc/self", "status") == DT_REG);
    check("dt_self_task", type_in("/proc/self", "task") == DT_DIR);
    check("dt_fd_0", type_in("/proc/self/fd", "0") == DT_LNK);

    // Every fd item is a link and leads to a readable target.
    DIR *d = opendir("/proc/self/fd");
    struct dirent *e;
    int all_links = 1, seen = 0;
    while ((e = readdir(d))) {
        if (e->d_name[0] == '.') continue;
        seen++;
        char dest[PATH_MAX];
        char path[64];
        snprintf(path, sizeof path, "/proc/self/fd/%s", e->d_name);
        if (e->d_type != DT_LNK) all_links = 0;
        if (readlink(path, dest, sizeof dest) < 0 && errno != ENOENT) all_links = 0;
    }
    closedir(d);
    check("fd_all_links", seen >= 3 && all_links);

    // lstat of /proc/self is a link, stat follows it.
    struct stat st;
    check("lstat_self_link", lstat("/proc/self", &st) == 0 && S_ISLNK(st.st_mode));
    check("stat_self_dir", stat("/proc/self", &st) == 0 && S_ISDIR(st.st_mode));
    char target[64];
    n = readlink("/proc/self", target, sizeof target - 1);
    target[n > 0 ? n : 0] = 0;
    check("self_is_the_pid", n > 0 && atoi(target) == getpid());
    check("via_pid", access("/proc/self/exe", R_OK) == 0);

    check("exe_readable", elf_size("/proc/self/exe") > 0);
    pid_t child = fork();
    if (child == 0) {
        char path[64];
        snprintf(path, sizeof path, "/proc/%d/exe", getppid());
        _exit(elf_size(path) <= 0);
    }
    int status = -1;
    check("parent_exe_readable", waitpid(child, &status, 0) == child && status == 0);
    check("large_exe", run_large(exe) == 0);

    // Exec through a relative path after chdir to the executable's folder.
    char dir[PATH_MAX];
    strcpy(dir, exe);
    *strrchr(dir, '/') = 0;
    if (chdir(dir[0] ? dir : "/") != 0) return 1;
    char *fresh[] = {"./proclinks", "reexec", 0};
    execv("./proclinks", fresh);
    check("execv", 0);
    return 1;
}
