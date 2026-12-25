// /proc/<pid>: the entries of a process itself and of another one of the container.
#define _GNU_SOURCE
#include <dirent.h>
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define MEGA (1024 * 1024)

static char text[1 << 20];

static const char *slurp(const char *pid, const char *name) {
    char path[128];
    snprintf(path, sizeof path, "/proc/%s/%s", pid, name);
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        snprintf(text, sizeof text, "errno %d", errno);
        return text;
    }
    size_t n = 0;
    ssize_t r;
    while (n < sizeof text - 1 && (r = read(fd, text + n, sizeof text - 1 - n)) > 0)
        n += r;
    text[n] = 0;
    close(fd);
    return text;
}

// The number after `key` at the start of a line.
static long field(const char *s, const char *key) {
    size_t len = strlen(key);
    for (const char *l = s; l; l = strchr(l, '\n'), l = l ? l + 1 : 0)
        if (!strncmp(l, key, len))
            return strtol(l + len, 0, 10);
    return -1;
}

// The line of a maps or smaps file whose mapping holds `at`; neighbours may have been merged.
static const char *holding(const char *s, void *at) {
    for (const char *l = s; l; l = strchr(l, '\n'), l = l ? l + 1 : 0) {
        char *end;
        unsigned long from = strtoul(l, &end, 16);
        if (*end == '-' && from <= (unsigned long)at && (unsigned long)at < strtoul(end + 1, 0, 16))
            return l;
    }
    return 0;
}

// The number of the line `key` of the smaps entry of the mapping that holds `at`.
static long mapping(const char *smaps, void *at, const char *key) {
    const char *l = holding(smaps, at);
    return l ? field(l, key) : -1;
}

static const char *link_of(const char *pid, const char *name) {
    static char target[2][256];
    static int i;
    char path[128];
    i ^= 1;
    snprintf(path, sizeof path, "/proc/%s/%s", pid, name);
    ssize_t n = readlink(path, target[i], sizeof target[i] - 1);
    if (n < 0)
        snprintf(target[i], sizeof target[i], "errno %d", errno);
    else
        target[i][n] = 0;
    return target[i];
}

static int listed(const char *pid, const char *dir, const char *name) {
    char path[128];
    snprintf(path, sizeof path, "/proc/%s/%s", pid, dir);
    DIR *d = opendir(path);
    if (!d)
        return -errno;
    int found = 0;
    for (struct dirent *e; (e = readdir(d));)
        found |= !strcmp(e->d_name, name);
    closedir(d);
    return found;
}

static long auxv_value(const char *pid, unsigned long kind) {
    char path[128];
    snprintf(path, sizeof path, "/proc/%s/auxv", pid);
    int fd = open(path, O_RDONLY);
    if (fd < 0)
        return -errno;
    Elf64_auxv_t a;
    long value = -1;
    while (read(fd, &a, sizeof a) == sizeof a && a.a_type != AT_NULL)
        if (a.a_type == kind)
            value = a.a_un.a_val;
    close(fd);
    return value;
}

// A written mapping of 4 MiB, and descriptor 20 on a file, 5 bytes in.
static char *prepare(const char *file) {
    char *m = mmap(0, 4 * MEGA, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memset(m, 1, 4 * MEGA);
    int fd = open(file, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
    if (write(fd, "0123456789", 10) != 10)
        exit(2);
    dup3(fd, 20, O_CLOEXEC);
    close(fd);
    lseek(20, 5, SEEK_SET);
    return m;
}

static void report(const char *who, const char *pid, char *m) {
    const char *s = slurp(pid, "maps");
    printf("%s maps %d stack %d\n", who, holding(s, m) != 0, strstr(s, "[stack]") != 0);
    s = slurp(pid, "smaps");
    printf("%s smaps %d %d %d\n", who, mapping(s, m, "Size:") >= 4096,
           mapping(s, m, "Rss:") >= 4096, mapping(s, m, "Private_Dirty:") >= 4096);
    s = slurp(pid, "smaps_rollup");
    printf("%s rollup %d %d\n", who, strstr(s, "[rollup]") != 0,
           field(s, "Rss:") >= 4096 && field(s, "Private_Dirty:") >= 4096 &&
               field(s, "Pss:") <= field(s, "Rss:"));
    printf("%s limits %d\n", who, strstr(slurp(pid, "limits"), "Max open files") != 0);
    printf("%s cgroup %s", who, slurp(pid, "cgroup"));
    printf("%s auxv %ld\n", who, auxv_value(pid, AT_PAGESZ));
    const char *target = strrchr(link_of(pid, "fd/20"), '/');
    printf("%s fd %d %d\n", who, target && strstr(target, ".tmp") != 0, listed(pid, "fd", "20"));
    s = slurp(pid, "fdinfo/20");
    printf("%s fdinfo %ld %d %d %d\n", who, field(s, "pos:"), strstr(s, "flags:\t02100002\n") != 0,
           field(s, "mnt_id:") > 0, listed(pid, "fdinfo", "20"));
    s = slurp(pid, "io");
    printf("%s io %d %d %d\n", who, field(s, "wchar:") >= 10, field(s, "syscw:") >= 1,
           field(s, "write_bytes:") >= 10);
    s = slurp(pid, "status");
    printf("%s status %ld %d %d\n", who, field(s, "Threads:"), field(s, "VmRSS:") >= 4096,
           field(s, "VmSize:") >= field(s, "VmRSS:"));
    printf("%s score %d\n", who, atoi(slurp(pid, "oom_score")) > 0);
}

int main(int argc, char **argv) {
    const char *file = argc > 1 ? argv[1] : "proc_entries.tmp";
    char *m = prepare(file);
    report("self", "self", m);
    const char *pid_ns = link_of("self", "ns/pid");
    printf("self ns %d %s\n", !strncmp(pid_ns, "pid:[4", 6), link_of("self", "ns/user"));
    char mine[64], net[64];
    snprintf(mine, sizeof mine, "%s", pid_ns);
    snprintf(net, sizeof net, "%s", link_of("self", "ns/net"));

    // io counts what was done, not a fixed number.
    long before = field(slurp("self", "io"), "rchar:");
    lseek(20, 0, SEEK_SET);
    char ten[10];
    if (read(20, ten, 10) != 10)
        return 2;
    long after = field(slurp("self", "io"), "rchar:");
    printf("self rchar %d\n", after - before >= 10);
    fflush(stdout);

    int ready[2];
    if (pipe(ready))
        return 2;
    pid_t child = fork();
    if (!child) {
        char *c = prepare(file);
        if (write(ready[1], &c, sizeof c) != sizeof c)
            _exit(2);
        for (;;)
            pause();
    }
    char *c;
    if (read(ready[0], &c, sizeof c) != sizeof c)
        return 2;
    char pid[16];
    snprintf(pid, sizeof pid, "%d", child);
    report("other", pid, c);
    printf("other ns %d %d\n", !strcmp(link_of(pid, "ns/pid"), mine),
           !strcmp(link_of(pid, "ns/net"), net));
    kill(child, SIGKILL);
    waitpid(child, 0, 0);

    // Another user's: root has no CAP_SYS_PTRACE in a container.
    child = fork();
    if (!child) {
        if (setgid(1000) || setuid(1000) || write(ready[1], &child, sizeof c) != sizeof c)
            _exit(2);
        for (;;)
            pause();
    }
    if (read(ready[0], &c, sizeof c) != sizeof c)
        return 2;
    snprintf(pid, sizeof pid, "%d", child);
    const char *names[] = {"maps", "smaps", "smaps_rollup", "io", "auxv", "environ"};
    for (int i = 0; i < 6; i++)
        printf("%s %s\n", names[i], slurp(pid, names[i]));
    printf("ns %s\n", link_of(pid, "ns/pid"));
    printf("world %d %d %d\n", !strncmp(slurp(pid, "status"), "Name:", 5),
           strstr(slurp(pid, "limits"), "Max open files") != 0,
           !strcmp(slurp(pid, "cgroup"), "0::/\n"));
    kill(child, SIGKILL);
    waitpid(child, 0, 0);
    unlink(file);
    return 0;
}
