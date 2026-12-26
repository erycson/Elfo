// VmLck (mm/mlock.c), VmPTE (the page tables of x86-64) and /proc/thread-self.
#define _GNU_SOURCE
#include <dirent.h>
#include <pthread.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>

#include "procread.h"

#define MB (1024 * 1024)

static long locked(void) { return number(read_of(0, 0, "status"), "VmLck"); }

static long tables(void) {
    // Measuring is not repeated at once.
    usleep(300000);
    return number(read_of(0, 0, "status"), "VmPTE");
}

// A measurement is repeated for some twenty times as long as it took, which on a busy machine is
// seconds: the count is waited for.
#define SOON(condition)                                  \
    do {                                                 \
        for (int tries = 0; tries < 100; tries++)        \
            if (condition)                               \
                break;                                   \
        CHECK(condition);                                \
    } while (0)

static char *map(size_t size, int flags) {
    return mmap(0, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | flags, -1, 0);
}

static void locks(void) {
    CHECK(locked() == 0);
    char *p = map(16 * MB, 0);
    CHECK(p != MAP_FAILED);
    CHECK(mlock(p + 100, 4096) == 0);
    CHECK(locked() == 8);
    CHECK(mlock(p, MB) == 0);
    CHECK(locked() == 1024);
    CHECK(madvise(p, 4096, MADV_DONTNEED) == -1 && errno == EINVAL);
    CHECK(munlock(p, 512 * 1024) == 0);
    CHECK(locked() == 512);
    CHECK(syscall(SYS_mlock2, p, MB, 1) == 0 && locked() == 1024);
    CHECK(syscall(SYS_mlock2, p, MB, 2) == -1 && errno == EINVAL);
    // RLIMIT_MEMLOCK is 8 MiB, and root in a container has no CAP_IPC_LOCK.
    CHECK(mlock(p, 16 * MB) == -1 && errno == ENOMEM);
    CHECK(locked() == 1024);
    CHECK(munmap(p, 256 * 1024) == 0);
    CHECK(locked() == 768);
    CHECK(mlock(p, 4096) == -1 && errno == ENOMEM);
    CHECK(munlock(p + 256 * 1024, 16 * MB - 256 * 1024) == 0);
    CHECK(locked() == 0);

    char *q = map(64 * 1024, MAP_LOCKED);
    CHECK(q != MAP_FAILED && locked() == 64);
    CHECK(munmap(q, 64 * 1024) == 0 && locked() == 0);
    CHECK(map(16 * MB, MAP_LOCKED) == MAP_FAILED && errno == EAGAIN);

    CHECK(mlockall(0) == -1 && errno == EINVAL);
    CHECK(mlockall(MCL_ONFAULT) == -1 && errno == EINVAL);
    CHECK(mlockall(8) == -1 && errno == EINVAL);
    CHECK(mlockall(MCL_FUTURE) == 0);
    CHECK(locked() == 0);
    q = map(64 * 1024, 0);
    CHECK(q != MAP_FAILED && locked() == 64);
    CHECK(map(16 * MB, 0) == MAP_FAILED && errno == EAGAIN);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(locked() == 0);
        _exit(0);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    CHECK(locked() == 64);
    CHECK(munlockall() == 0 && locked() == 0);
    // Everything that is mapped now is past the limit.
    CHECK(mlockall(MCL_CURRENT) == -1 && errno == ENOMEM);
    CHECK(munmap(p + 256 * 1024, 16 * MB - 256 * 1024) == 0);
    CHECK(mlockall(MCL_CURRENT) == 0);
    long all = locked();
    CHECK(all > 100 && all < 8192 && all <= number(read_of(0, 0, "status"), "VmSize"));
    CHECK(munlockall() == 0);

    struct rlimit none = {0, 0};
    CHECK(setrlimit(RLIMIT_MEMLOCK, &none) == 0);
    CHECK(mlock(q, 4096) == -1 && errno == EPERM);
    CHECK(mlockall(MCL_CURRENT) == -1 && errno == EPERM);
}

static void page_tables(void) {
    sleep(3);
    long before = tables();
    CHECK(before > 0 && before < 200);
    char *p = map(64 * MB, MAP_NORESERVE);
    CHECK(p != MAP_FAILED);
    // Nothing is mapped yet.
    CHECK(tables() == before);
    for (int i = 0; i < 32; i++)
        p[i * 2 * MB] = 1;
    // 31 to 33 tables of pages (the ends of the mapping may share one with a neighbour), and
    // perhaps one more of each level above.
    long added;
    SOON((added = tables() - before) >= 124 && added <= 140);
    CHECK(munmap(p, 64 * MB) == 0);
    SOON(tables() <= before + 8);
}

static void thread_self_of(const char *name) {
    char want[64], got[64] = {0}, path[96];
    int tid = syscall(SYS_gettid);
    snprintf(want, sizeof want, "%d/task/%d", getpid(), tid);
    CHECK(readlink("/proc/thread-self", got, sizeof got - 1) == (ssize_t)strlen(want));
    CHECK(!strcmp(got, want));
    struct stat s;
    CHECK(lstat("/proc/thread-self", &s) == 0 && S_ISLNK(s.st_mode));
    CHECK(stat("/proc/thread-self", &s) == 0 && S_ISDIR(s.st_mode));
    char text[4096] = {0};
    int f = open("/proc/thread-self/stat", O_RDONLY);
    CHECK(f >= 0 && read(f, text, sizeof text - 1) > 0);
    close(f);
    CHECK(stat_is(text, tid, name));
    memset(text, 0, sizeof text);
    f = open("/proc/thread-self/comm", O_RDONLY);
    CHECK(f >= 0 && read(f, text, sizeof text - 1) > 0);
    close(f);
    snprintf(path, sizeof path, "%s\n", name);
    CHECK(!strcmp(text, path));
    CHECK(access("/proc/thread-self/fd/0", F_OK) == 0);
}

static void *second(void *arg) {
    prctl(PR_SET_NAME, "second");
    thread_self_of("second");
    return arg;
}

int main(void) {
    alarm(60);
    prctl(PR_SET_NAME, "memlock");
    thread_self_of("memlock");
    pthread_t t;
    CHECK(pthread_create(&t, 0, second, 0) == 0 && pthread_join(t, 0) == 0);
    int seen = 0;
    DIR *d = opendir("/proc");
    CHECK(d);
    for (struct dirent *e; (e = readdir(d));)
        seen += !strcmp(e->d_name, "thread-self") && e->d_type == DT_LNK;
    closedir(d);
    CHECK(seen == 1);
    page_tables();
    locks();
    puts("end 0");
    return 0;
}
