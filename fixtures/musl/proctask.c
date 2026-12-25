// The ids of a task in /proc (fs/proc/array.c): Pid is the thread and Tgid its process, stat starts
// with the tid, and /proc/<tid> of a thread that is not the first opens though it is not listed
// (fs/proc/base.c proc_pid_lookup).
#define _GNU_SOURCE
#include <dirent.h>
#include <pthread.h>
#include <sys/prctl.h>
#include <sys/wait.h>

#include "procread.h"

static int told[2];

static void *idle(void *arg) {
    CHECK(prctl(PR_SET_NAME, "worker") == 0);
    pid_t tid = gettid();
    CHECK(write(told[1], &tid, sizeof tid) == sizeof tid);
    for (;;)
        pause();
    return arg;
}

static pid_t thread(void) {
    pthread_t t;
    pid_t tid;
    CHECK(pipe(told) == 0);
    CHECK(pthread_create(&t, 0, idle, 0) == 0);
    CHECK(read(told[0], &tid, sizeof tid) == sizeof tid);
    return tid;
}

// What is seen of thread `tid` of process `pid`, whose parent is `parent`.
static void look(int pid, int tid, int parent) {
    const char *s = read_of(pid, tid, "status");
    CHECK(!strcmp(line(s, "Name"), "worker"));
    CHECK(number(s, "Pid") == tid && number(s, "Tgid") == pid);
    CHECK(number(s, "PPid") == parent);
    CHECK(stat_is(read_of(pid, tid, "stat"), tid, "worker"));
    s = read_of(tid, 0, "status");
    CHECK(number(s, "Pid") == tid && number(s, "Tgid") == pid);
    CHECK(!strcmp(read_of(tid, 0, "comm"), "worker\n"));
    CHECK(stat_is(read_of(tid, 0, "stat"), tid, "worker"));
    CHECK(!strcmp(read_of(tid, pid, "comm"), "proctask\n"));
    CHECK(strstr(read_of(tid, 0, "cmdline"), "proctask"));
    CHECK(number(read_of(pid, 0, "status"), "Pid") == pid);
    char name[32];
    snprintf(name, sizeof name, "%d", tid);
    DIR *d = opendir("/proc");
    CHECK(d);
    for (struct dirent *e; (e = readdir(d));)
        CHECK(strcmp(e->d_name, name));
    closedir(d);
}

int main(void) {
    alarm(60);
    int tid = thread();
    look(getpid(), tid, getppid());

    int p[2];
    CHECK(pipe(p) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        alarm(30);
        CHECK(prctl(PR_SET_NAME, "proctask") == 0);
        int other = thread();
        CHECK(write(p[1], &other, sizeof other) == sizeof other);
        for (;;)
            pause();
    }
    int other;
    CHECK(read(p[0], &other, sizeof other) == sizeof other);
    look(child, other, getpid());
    CHECK(kill(child, SIGKILL) == 0);
    CHECK(waitpid(child, 0, 0) == child);
    puts("end 0");
    return 0;
}
