/* Every way of counting processors, on one line, and what the calls of io_uring answer. */
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

static int lines(const char *path, const char *start) {
    char l[4096];
    int n = 0;
    FILE *f = fopen(path, "r");
    if (!f) return -1;
    while (fgets(l, sizeof l, f))
        n += !strncmp(l, start, strlen(start)) && l[strlen(start)] != ' ';
    fclose(f);
    return n;
}

static void text(const char *name, const char *path) {
    char l[256] = "?";
    FILE *f = fopen(path, "r");
    if (f && fgets(l, sizeof l, f)) l[strcspn(l, "\n")] = 0;
    if (f) fclose(f);
    printf(" %s=%s", name, l);
}

int main(void) {
    cpu_set_t s;
    /* As a runtime that asks for all of them: what it cannot have is left out. */
    memset(&s, 0xff, sizeof s);
    int set = sched_setaffinity(0, sizeof s, &s);
    CPU_ZERO(&s);
    sched_getaffinity(0, sizeof s, &s);
    printf("set=%d affinity=%d sysconf=%ld cpuinfo=%d stat=%d", set, CPU_COUNT(&s),
           sysconf(_SC_NPROCESSORS_ONLN), lines("/proc/cpuinfo", "processor"), lines("/proc/stat", "cpu"));
    text("online", "/sys/devices/system/cpu/online");
    text("cgroup", "/sys/fs/cgroup/cpuset.cpus.effective");
    text("max", "/sys/fs/cgroup/cpu.max");
    printf(" uring=");
    for (long nr = 425; nr <= 427; nr++) {
        errno = 0;
        printf("%s,", syscall(nr, 0, 0, 0, 0, 0, 0) == -1 && errno == EPERM ? "EPERM" : "other");
    }
    printf("\n");
    return 0;
}
