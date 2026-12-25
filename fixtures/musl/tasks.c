// What counts as a task: zombies for pids.current, and the tasks of a user for RLIMIT_NPROC.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

static int current(void) {
    char b[32] = {0};
    int fd = open("/sys/fs/cgroup/pids.current", O_RDONLY);
    if (read(fd, b, sizeof b - 1) < 1)
        return -1;
    close(fd);
    return atoi(b);
}

// A child that has ended and was not reaped.
static pid_t zombie(void) {
    pid_t c = fork();
    if (!c)
        _exit(0);
    siginfo_t si;
    if (c > 0 && waitid(P_PID, c, &si, WEXITED | WNOWAIT))
        exit(2);
    return c;
}

static pid_t idle(void) {
    pid_t c = fork();
    if (!c)
        for (;;)
            pause();
    return c;
}

static void end(pid_t c) {
    kill(c, SIGKILL);
    waitpid(c, 0, 0);
}

static void *nothing(void *a) { return a; }

static int thread(void) {
    pthread_t t;
    int e = pthread_create(&t, 0, nothing, 0);
    if (!e)
        pthread_join(t, 0);
    return e;
}

int main(void) {
    printf("alone %d\n", current());
    pid_t z = zombie();
    printf("zombie %d\n", current());
    waitpid(z, 0, 0);
    printf("reaped %d\n", current());

    // With SIGCHLD ignored there is no zombie.
    signal(SIGCHLD, SIG_IGN);
    if (!fork())
        _exit(0);
    wait(0);
    printf("ignored %d\n", current());
    signal(SIGCHLD, SIG_DFL);

    struct rlimit three = {3, 3};
    if (setrlimit(RLIMIT_NPROC, &three))
        return 2;
    // Root is not held to the limit.
    pid_t a = idle(), b = idle(), c = idle();
    printf("root %d\n", a > 0 && b > 0 && c > 0);
    end(a);
    end(b);
    end(c);

    fflush(stdout);
    if (setgid(1000) || setuid(1000))
        return 2;
    // Threads are tasks: this process and two children fill the limit of 3.
    a = idle();
    z = zombie();
    printf("third %d\n", a > 0 && z > 0);
    pid_t over = fork();
    if (!over)
        _exit(0);
    printf("fork %d %d\n", over, over < 0 ? errno : 0);
    printf("thread %d\n", thread());
    waitpid(z, 0, 0);
    printf("thread %d\n", thread());
    end(a);
    return 0;
}
