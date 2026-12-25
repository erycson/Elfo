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
#include <sys/shm.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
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

// Everything maps says of the mapping that holds `at`: 1 if it is what `stat` and the call say.
static int maps_as(const char *pid, void *at, const char *perms, long off, const char *name,
                   dev_t dev, ino_t ino) {
    const char *l = holding(slurp(pid, "maps"), at);
    unsigned long from, to, offset, inode;
    unsigned major, minor;
    char p[8], path[512] = "";
    if (!l)
        return -1;
    char line[1024];
    snprintf(line, sizeof line, "%.*s", (int)strcspn(l, "\n"), l);
    if (sscanf(line, "%lx-%lx %7s %lx %x:%x %lu %511[^\n]", &from, &to, p, &offset, &major, &minor,
               &inode, path) < 7)
        return -2;
    int good = !strcmp(p, perms) && !strcmp(path, name) && major == major(dev) &&
               minor == minor(dev) && inode == ino && (!*name || line + 73 == strstr(line, name)) &&
               (off < 0 || offset == (unsigned long)off);
    if (!good)
        fprintf(stderr, "%s: %s; expected %s %lx %x:%x %lu %s\n", pid, line, perms, off, major(dev),
                minor(dev), ino, name);
    return good;
}

static int changed;

// One mapping of each kind, as this process and another one see them.
static void kinds(const char *file) {
    char full[512], exe[512], shown[600];
    struct stat f, e, m;
    if (!realpath(file, full) || !realpath("/proc/self/exe", exe) || stat(full, &f) || stat(exe, &e))
        exit(3);
    int fd = open(file, O_RDWR);
    if (ftruncate(fd, 5 * 4096))
        exit(3);
    int mem = memfd_create("seen", 0);
    if (ftruncate(mem, 4096) || fstat(mem, &m))
        exit(3);
    int rw = PROT_READ | PROT_WRITE;
    // Apart from each other: what is alike and adjacent is one mapping.
    char *shared = mmap(0, 2 * 4096, rw, MAP_SHARED, fd, 4096);
    char *private = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 3 * 4096);
    char *code = mmap(0, 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE, fd, 2 * 4096);
    char *anon = mmap(0, 4096, rw, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    char *zero = mmap(0, 4096, rw, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    char *memory = mmap(0, 4096, rw, MAP_SHARED, mem, 0);
    int id = shmget(0x5ee, 4096, IPC_CREAT | 0600);
    char *segment = shmat(id, 0, 0);
    // musl has no sbrk.
    char *heap = (char *)syscall(SYS_brk, 0);
    syscall(SYS_brk, heap + 8192);
    char stack;
    int to[2], back[2];
    if (pipe(to) || pipe(back))
        exit(3);
    pid_t child = fork();
    if (!child) {
        char c;
        for (;;)
            if (read(to[0], &c, 1) != 1)
                _exit(0);
    }
    char pid[2][16] = {"self"};
    snprintf(pid[1], sizeof pid[1], "%d", child);
    for (int i = 0; i < 2; i++) {
        const char *p = pid[i];
        printf("%s files %d %d %d\n", i ? "other" : "self",
               maps_as(p, shared, "rw-s", 4096, full, f.st_dev, f.st_ino),
               maps_as(p, private, "r--p", 3 * 4096, full, f.st_dev, f.st_ino),
               maps_as(p, code, "r-xp", 2 * 4096, full, f.st_dev, f.st_ino));
        printf("%s program %d %d\n", i ? "other" : "self",
               maps_as(p, (void *)kinds, "r-xp", -1, exe, e.st_dev, e.st_ino),
               maps_as(p, &changed, "rw-p", -1, "", 0, 0) == 1 ||
                   maps_as(p, &changed, "rw-p", -1, exe, e.st_dev, e.st_ino) == 1);
        printf("%s memory %d %d %d %d\n", i ? "other" : "self",
               maps_as(p, anon, "rw-p", 0, "", 0, 0), maps_as(p, heap, "rw-p", 0, "[heap]", 0, 0),
               maps_as(p, &stack, "rw-p", 0, "[stack]", 0, 0),
               maps_as(p, memory, "rw-s", 0, "/memfd:seen (deleted)", m.st_dev, m.st_ino));
        const char *l = holding(slurp(p, "maps"), zero);
        printf("%s shared %d", i ? "other" : "self", l && strstr(l, "/dev/zero (deleted)\n") > l);
        l = holding(slurp(p, "maps"), segment);
        printf(" %d\n", l && strstr(l, "/SYSV000005ee (deleted)\n") > l);
    }
    // A file removed while it is mapped.
    unlink(file);
    fstat(fd, &f);
    snprintf(shown, sizeof shown, "%s (deleted)", full);
    printf("self removed %d\n", maps_as("self", private, "r--p", 3 * 4096, shown, f.st_dev, f.st_ino));
    close(to[1]);
    kill(child, SIGKILL);
    waitpid(child, 0, 0);
    shmdt(segment);
    shmctl(id, IPC_RMID, 0);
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
    fflush(stdout);
    kinds(file);
    return 0;
}
