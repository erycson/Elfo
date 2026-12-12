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

int main(int argc, char **argv) {
    char exe[PATH_MAX];
    ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
    if (n < 0) n = 0;
    exe[n] = 0;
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
