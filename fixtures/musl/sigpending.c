// RLIMIT_SIGPENDING (__sigqueue_alloc, __send_signal_locked): its default, and what each way of
// sending a signal gets past it.
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/sysinfo.h>
#include <sys/wait.h>
#include <time.h>

#include "procread.h"

static int queued(void) { return atoi(line(read_of(0, 0, "status"), "SigQ")); }

static int take(sigset_t *set, siginfo_t *info) {
    return sigtimedwait(set, info, &(struct timespec){0});
}

int main(void) {
    alarm(60);
    // Half of the threads the machine may have, which take an eighth of its memory with stacks
    // of 16 KiB.
    struct rlimit limit;
    CHECK(getrlimit(RLIMIT_SIGPENDING, &limit) == 0);
    struct sysinfo machine;
    CHECK(sysinfo(&machine) == 0);
    unsigned long long ram = (unsigned long long)machine.totalram * machine.mem_unit;
    char text[64] = {0};
    int f = open("/proc/sys/kernel/threads-max", O_RDONLY);
    CHECK(f >= 0 && read(f, text, sizeof text - 1) > 0);
    close(f);
    unsigned long long threads = strtoull(text, 0, 10);
    CHECK(threads > ram / (1 << 18) && threads <= ram / (1 << 16));
    CHECK(limit.rlim_cur == threads / 2 && limit.rlim_max == limit.rlim_cur);

    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGRTMIN);
    sigaddset(&set, SIGRTMIN + 1);
    sigaddset(&set, SIGUSR1);
    CHECK(sigprocmask(SIG_BLOCK, &set, 0) == 0);

    struct rlimit four = {4, limit.rlim_max};
    CHECK(setrlimit(RLIMIT_SIGPENDING, &four) == 0);
    union sigval v = {0};
    for (v.sival_int = 0; v.sival_int < 4; v.sival_int++)
        CHECK(sigqueue(getpid(), SIGRTMIN, v) == 0);
    CHECK(queued() == 4);
    CHECK(sigqueue(getpid(), SIGRTMIN, v) == -1 && errno == EAGAIN);
    CHECK(sigqueue(getpid(), SIGRTMIN + 1, v) == -1 && errno == EAGAIN);
    // tgkill carries a code of the sender, and is refused too; kill is delivered without it.
    CHECK(syscall(SYS_tgkill, getpid(), syscall(SYS_gettid), SIGRTMIN + 1) == -1 && errno == EAGAIN);
    CHECK(kill(getpid(), SIGRTMIN + 1) == 0);
    CHECK(kill(getpid(), SIGRTMIN + 1) == 0);
    // A signal below the real-time ones is never refused.
    CHECK(sigqueue(getpid(), SIGUSR1, v) == 0);
    siginfo_t info;
    for (int i = 0; i < 4; i++) {
        sigset_t first;
        sigemptyset(&first);
        sigaddset(&first, SIGRTMIN);
        CHECK(take(&first, &info) == SIGRTMIN && info.si_value.sival_int == i);
    }
    CHECK(take(&set, &info) == SIGUSR1 && info.si_code == SI_USER && info.si_pid == 0);
    CHECK(take(&set, &info) == SIGRTMIN + 1 && info.si_code == SI_USER);
    CHECK(take(&set, &info) == -1 && errno == EAGAIN);
    CHECK(queued() == 0);

    // To another process: its own limit counts, and each instance arrives.
    int go[2], done[2];
    CHECK(pipe(go) == 0 && pipe(done) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        char c;
        struct rlimit three = {3, limit.rlim_max};
        CHECK(setrlimit(RLIMIT_SIGPENDING, &three) == 0);
        CHECK(write(done[1], "a", 1) == 1);
        CHECK(read(go[0], &c, 1) == 1);
        CHECK(queued() == 3);
        for (int i = 0; i < 3; i++)
            CHECK(take(&set, &info) == SIGRTMIN && info.si_value.sival_int == 10 + i);
        CHECK(take(&set, &info) == -1 && errno == EAGAIN);
        _exit(0);
    }
    char c;
    CHECK(read(done[0], &c, 1) == 1);
    for (int i = 0; i < 3; i++) {
        v.sival_int = 10 + i;
        CHECK(sigqueue(child, SIGRTMIN, v) == 0);
    }
    CHECK(sigqueue(child, SIGRTMIN, v) == -1 && errno == EAGAIN);
    CHECK(write(go[1], "g", 1) == 1);
    int status;
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    puts("end 0");
    return 0;
}
