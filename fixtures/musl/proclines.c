// Lines of /proc/<pid>/status that come from the table of descriptors and the signal queue
// (fs/proc/array.c task_state and task_sig, fs/file.c alloc_fdtable).
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>

#include "procread.h"

static int sent(void) {
    const char *q = line(read_of(0, 0, "status"), "SigQ");
    return atoi(q);
}

static void lines_of_status(void) {
    const char *s = read_of(0, 0, "status");
    CHECK(number(s, "FDSize") == 64);
    CHECK(!strcmp(line(s, "VmPin"), "       0 kB"));

    // The table of descriptors grows in steps and does not shrink; fork makes one that fits.
    CHECK(dup2(1, 100) == 100);
    CHECK(number(read_of(0, 0, "status"), "FDSize") == 128);
    CHECK(dup2(1, 200) == 200);
    CHECK(number(read_of(0, 0, "status"), "FDSize") == 256);
    CHECK(close(100) == 0 && close(200) == 0);
    CHECK(number(read_of(0, 0, "status"), "FDSize") == 256);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(number(read_of(0, 0, "status"), "FDSize") == 64);
        _exit(0);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child && status == 0);

    // SigQ: what is queued and RLIMIT_SIGPENDING.
    struct rlimit limit;
    CHECK(getrlimit(RLIMIT_SIGPENDING, &limit) == 0);
    char want[64];
    snprintf(want, sizeof want, "0/%llu", (unsigned long long)limit.rlim_cur);
    CHECK(!strcmp(line(read_of(0, 0, "status"), "SigQ"), want));
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGRTMIN);
    CHECK(sigprocmask(SIG_BLOCK, &set, 0) == 0);
    union sigval v = {0};
    for (int i = 0; i < 3; i++)
        CHECK(sigqueue(getpid(), SIGRTMIN, v) == 0);
    CHECK(sent() == 3);
    siginfo_t info;
    CHECK(sigwaitinfo(&set, &info) == SIGRTMIN);
    CHECK(sent() == 2);
    while (sigtimedwait(&set, &info, &(struct timespec){0}) == SIGRTMIN)
        ;
    CHECK(sent() == 0);
}

int main(void) {
    alarm(60);
    lines_of_status();
    puts("end 0");
    return 0;
}
