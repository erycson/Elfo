// /proc and getrusage: what a process has in memory, by status, stat, statm and smaps, and what
// the children it waited for used.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/times.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static char text[1 << 20];

static const char *slurp(const char *path) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        snprintf(text, sizeof text, "errno %d", errno);
        return text;
    }
    size_t n = 0;
    ssize_t r;
    while (n < sizeof text - 1 && (r = read(fd, text + n, sizeof text - 1 - n)) > 0) n += r;
    text[n] = 0;
    close(fd);
    return text;
}

static long field(const char *s, const char *key) {
    size_t len = strlen(key);
    for (const char *l = s; l; l = strchr(l, '\n'), l = l ? l + 1 : 0)
        if (!strncmp(l, key, len)) return strtol(l + len, 0, 10);
    return -1;
}

static int near(long a, long b) { return labs(a - b) <= 1024; }

static void memory(const char *pid) {
    char path[64];
    snprintf(path, sizeof path, "/proc/%s/smaps_rollup", pid);
    const char *s = slurp(path);
    long rss = field(s, "Rss:"), anon = field(s, "Anonymous:");
    printf("rollup %d %d %d\n", field(s, "Referenced:") > 0 && field(s, "Referenced:") <= rss,
           field(s, "Swap:") >= 0, field(s, "SwapPss:") >= 0);
    snprintf(path, sizeof path, "/proc/%s/status", pid);
    s = slurp(path);
    long size = field(s, "VmSize:");
    printf("status %d %d %d %d\n", near(rss, field(s, "VmRSS:")), near(anon, field(s, "RssAnon:")),
           field(s, "VmRSS:") == field(s, "RssAnon:") + field(s, "RssFile:") + field(s, "RssShmem:"),
           field(s, "VmHWM:") >= field(s, "VmRSS:") && field(s, "VmPeak:") >= size);
    snprintf(path, sizeof path, "/proc/%s/statm", pid);
    long a = 0, b = 0, c = 0;
    sscanf(slurp(path), "%ld %ld %ld", &a, &b, &c);
    printf("statm %d %d %d\n", near(a * 4, size), near(b * 4, rss), c <= b);
    snprintf(path, sizeof path, "/proc/%s/stat", pid);
    s = slurp(path);
    for (int i = 1; i < 23 && s; i++) s = strchr(s, ' '), s = s ? s + 1 : 0;
    sscanf(s, "%ld %ld", &a, &b);
    printf("stat %d %d\n", near(a / 1024, size), near(b * 4, rss));
}

static void work(int n) {
    char b[1000];
    int in = open("/dev/zero", O_RDONLY), out = open("/dev/null", O_WRONLY);
    for (int i = 0; i < n; i++)
        if (read(in, b, 1000) != 1000 || write(out, b, 1000) != 1000) _exit(9);
    struct timespec t;
    do clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &t);
    while (t.tv_sec == 0 && t.tv_nsec < 200000000);
}

static void children(void) {
    struct rusage before, after, both;
    long r = field(slurp("/proc/self/io"), "wchar:");
    getrusage(RUSAGE_CHILDREN, &before);
    // A child with one of its own, which it waits for.
    pid_t p = fork();
    if (!p) {
        if (!(p = fork())) {
            size_t n = 32 << 20;
            memset(mmap(0, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0), 1, n);
            work(300);
            _exit(0);
        }
        waitpid(p, 0, 0);
        work(200);
        // Killed: what it did counts all the same.
        kill(getpid(), SIGKILL);
        for (;;) pause();
    }
    siginfo_t info;
    waitid(P_PID, p, &info, WEXITED | WNOWAIT);
    printf("not yet %d\n", field(slurp("/proc/self/io"), "wchar:") - r < 1000);
    wait4(p, 0, 0, &both);
    getrusage(RUSAGE_CHILDREN, &after);
    long w = field(slurp("/proc/self/io"), "wchar:") - r;
    printf("io %d\n", w >= 500000 && w < 501000);
#define MS(u) ((u).ru_utime.tv_sec * 1000 + (u).ru_utime.tv_usec / 1000 + \
               (u).ru_stime.tv_sec * 1000 + (u).ru_stime.tv_usec / 1000)
    printf("times %d %d %d\n", MS(before) < 150, MS(both) >= 350, MS(after) >= 350);
    printf("maxrss %d %d\n", both.ru_maxrss >= 32 << 10, after.ru_maxrss >= 32 << 10);
    struct tms t;
    times(&t);
    printf("cutime %d\n", t.tms_cutime + t.tms_cstime >= 35);
    long u = 0, s = 0;
    const char *f = slurp("/proc/self/stat");
    for (int i = 1; i < 16 && f; i++) f = strchr(f, ' '), f = f ? f + 1 : 0;
    sscanf(f, "%ld %ld", &u, &s);
    printf("stat %d\n", u + s >= 35);
    // Ignored, SIGCHLD leaves nobody to add it.
    signal(SIGCHLD, SIG_IGN);
    r = field(slurp("/proc/self/io"), "wchar:");
    if (!fork()) {
        work(100);
        _exit(0);
    }
    wait(0);
    printf("ignored %d\n", field(slurp("/proc/self/io"), "wchar:") - r < 1000);
}

int main(int argc, char **argv) {
    if (argc > 1) {
        // Under --init: what pid 1 shows.
        printf("%s", slurp("/proc/1/cgroup"));
        printf("limits %d\n", strstr(slurp("/proc/1/limits"), "Max open files") != 0);
        printf("mounts %d\n", strstr(slurp("/proc/1/mountinfo"), " / ") != 0);
        return 0;
    }
    size_t n = 8 << 20;
    char *m = mmap(0, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memset(m, 1, n);
    char *z = mmap(0, n, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    memset(z, 1, n);
    memory("self");
    long shmem = field(slurp("/proc/self/status"), "RssShmem:");
    printf("shmem %d\n", shmem == 8192);
    int to[2];
    pipe(to);
    pid_t p = fork();
    if (!p) {
        char c;
        close(to[1]);
        read(to[0], &c, 1);
        _exit(0);
    }
    char pid[16];
    snprintf(pid, sizeof pid, "%d", p);
    memory(pid);
    close(to[1]);
    waitpid(p, 0, 0);
    umask(027);
    printf("umask %d\n", strstr(slurp("/proc/self/status"), "\nUmask:\t0027\n") != 0);
    children();
    struct utsname u;
    uname(&u);
    char line[256];
    snprintf(line, sizeof line, "Linux version %s (", u.release);
    const char *v = slurp("/proc/version");
    size_t end = strlen(u.version);
    struct stat st;
    printf("version %d %d %d\n", !strncmp(v, line, strlen(line)),
           strlen(v) > end && !strncmp(v + strlen(v) - end - 1, u.version, end) &&
               v[strlen(v) - 1] == '\n',
           stat("/proc/version", &st) == 0 && (st.st_mode & 0777) == 0444);
    errno = 0;
    printf("vdso %lu %d\n", getauxval(AT_SYSINFO_EHDR), errno == ENOENT);
    return 0;
}
