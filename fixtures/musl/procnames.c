// The name of a process and of its threads, as /proc and prctl show it (kernel/sys.c PR_SET_NAME,
// fs/proc/base.c comm_write, fs/exec.c begin_new_exec). Without arguments it checks; "time" prints
// how long status takes to read.
#define _GNU_SOURCE
#include <pthread.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <time.h>

#include "procread.h"

static int go[2], told[2];
static pid_t worker_tid;

static void *worker(void *arg) {
    char name[16], c;
    CHECK(prctl(PR_GET_NAME, name) == 0);
    // A new thread has the name of the one that made it.
    CHECK(!strcmp(name, arg));
    worker_tid = gettid();
    CHECK(write(told[1], "a", 1) == 1);
    CHECK(read(go[0], &c, 1) == 1);
    CHECK(prctl(PR_GET_NAME, name) == 0);
    CHECK(!strcmp(name, "worker-1"));
    CHECK(write(told[1], "b", 1) == 1);
    CHECK(read(go[0], &c, 1) == 1);
    return 0;
}

static void names_of_threads(void) {
    char name[16], c;
    pid_t pid = getpid();
    CHECK(prctl(PR_GET_NAME, name) == 0);
    CHECK(!strcmp(name, "procnames"));
    CHECK(!strcmp(read_of(0, 0, "comm"), "procnames\n"));

    CHECK(prctl(PR_SET_NAME, "a-very-long-name-here") == 0);
    CHECK(prctl(PR_GET_NAME, name) == 0);
    CHECK(!strcmp(name, "a-very-long-nam"));
    CHECK(!strcmp(read_of(0, 0, "comm"), "a-very-long-nam\n"));
    CHECK(!strcmp(line(read_of(0, 0, "status"), "Name"), "a-very-long-nam"));
    CHECK(stat_is(read_of(0, 0, "stat"), pid, "a-very-long-nam"));
    CHECK(prctl(PR_SET_NAME, "main") == 0);

    CHECK(pipe(go) == 0 && pipe(told) == 0);
    pthread_t t;
    CHECK(pthread_create(&t, 0, worker, "main") == 0);
    CHECK(read(told[0], &c, 1) == 1);
    int tid = worker_tid;
    CHECK(pthread_setname_np(t, "worker-1") == 0);
    CHECK(pthread_getname_np(t, name, sizeof name) == 0);
    CHECK(!strcmp(name, "worker-1"));
    CHECK(write(go[1], "a", 1) == 1);
    CHECK(read(told[0], &c, 1) == 1);
    CHECK(!strcmp(read_of(0, 0, "comm"), "main\n"));
    CHECK(!strcmp(read_of(pid, tid, "comm"), "worker-1\n"));
    CHECK(!strcmp(read_of(pid, pid, "comm"), "main\n"));

    // Written as it comes, up to 15 bytes; the count is all that was given.
    CHECK(put(0, 0, "x\ny\\z") == 5);
    CHECK(!strcmp(read_of(0, 0, "comm"), "x\ny\\z\n"));
    CHECK(!strcmp(line(read_of(0, 0, "status"), "Name"), "x\\ny\\\\z"));
    CHECK(put(0, 0, "twenty bytes of name") == 20);
    CHECK(!strcmp(read_of(0, 0, "comm"), "twenty bytes of\n"));
    CHECK(put(pid, tid, "worker-2") == 8);
    CHECK(!strcmp(read_of(pid, tid, "comm"), "worker-2\n"));

    CHECK(write(go[1], "b", 1) == 1);
    CHECK(pthread_join(t, 0) == 0);
    CHECK(prctl(PR_SET_NAME, "main") == 0);
}

static int child_tell[2], child_go[2];

static void *idle(void *out) {
    CHECK(prctl(PR_SET_NAME, "child-thread") == 0);
    pid_t tid = gettid();
    CHECK(write(child_tell[1], &tid, sizeof tid) == sizeof tid);
    for (;;)
        pause();
    return out;
}

// What one process sees of another, and what fork and execve leave of a name.
static void names_of_others(const char *self) {
    CHECK(pipe(child_tell) == 0 && pipe(child_go) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        alarm(30);
        char name[16], c;
        CHECK(prctl(PR_GET_NAME, name) == 0);
        CHECK(!strcmp(name, "main"));
        CHECK(prctl(PR_SET_NAME, "child-name") == 0);
        pthread_t t;
        CHECK(pthread_create(&t, 0, idle, 0) == 0);
        CHECK(read(child_go[0], &c, 1) == 1);
        execl(self, self, "named", (char *)0);
        _exit(1);
    }
    pid_t tid;
    CHECK(read(child_tell[0], &tid, sizeof tid) == sizeof tid);
    CHECK(!strcmp(read_of(child, 0, "comm"), "child-name\n"));
    CHECK(!strcmp(line(read_of(child, 0, "status"), "Name"), "child-name"));
    CHECK(stat_is(read_of(child, 0, "stat"), child, "child-name"));
    CHECK(!strcmp(read_of(child, tid, "comm"), "child-thread\n"));
    CHECK(!strcmp(read_of(child, child, "comm"), "child-name\n"));
    CHECK(!strcmp(line(read_of(child, tid, "status"), "Name"), "child-thread"));
    CHECK(strstr(read_of(child, tid, "stat"), " (child-thread) "));
    // Only the threads of a process write its names.
    errno = 0;
    CHECK(put(child, 0, "mine") == -1 && errno == EINVAL);
    CHECK(!strcmp(read_of(child, 0, "comm"), "child-name\n"));

    // The new program has its own name.
    CHECK(write(child_go[1], "a", 1) == 1);
    int status;
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static int by_value(const void *a, const void *b) {
    long x = *(const long *)a, y = *(const long *)b;
    return x < y ? -1 : x > y;
}

// The median of 20 reads, in microseconds.
static long median(int id) {
    long times[20];
    for (int i = 0; i < 20; i++) {
        struct timespec a, b;
        clock_gettime(CLOCK_MONOTONIC, &a);
        read_of(id, 0, "status");
        clock_gettime(CLOCK_MONOTONIC, &b);
        times[i] = (b.tv_sec - a.tv_sec) * 1000000 + (b.tv_nsec - a.tv_nsec) / 1000;
    }
    qsort(times, 20, sizeof times[0], by_value);
    return (times[9] + times[10]) / 2;
}

int main(int argc, char **argv) {
    alarm(60);
    if (argc > 1 && !strcmp(argv[1], "named")) {
        char name[16];
        CHECK(prctl(PR_GET_NAME, name) == 0);
        CHECK(!strcmp(name, "procnames"));
        CHECK(!strcmp(read_of(0, 0, "comm"), "procnames\n"));
        return 0;
    }
    if (argc > 1 && !strcmp(argv[1], "time")) {
        int p[2];
        CHECK(pipe(p) == 0);
        pid_t child = fork();
        CHECK(child >= 0);
        if (child == 0) {
            alarm(30);
            pause();
            _exit(0);
        }
        printf("self %ld us, other %ld us\n", median(0), median(child));
        kill(child, SIGKILL);
        waitpid(child, 0, 0);
        return 0;
    }
    char self[256];
    ssize_t n = readlink("/proc/self/exe", self, sizeof self - 1);
    CHECK(n > 0);
    self[n] = 0;
    names_of_threads();
    names_of_others(self);
    puts("end 0");
    return 0;
}
