// File locks: fcntl (POSIX and OFD) and flock, between fork processes.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/wait.h>
#include <unistd.h>

#define OK(c)                                                              \
    do {                                                                   \
        if (!(c)) {                                                        \
            printf("failed line %d: %s (errno %d)\n", __LINE__, #c, errno); \
            fflush(stdout);                                                \
            _exit(1);                                                      \
        }                                                                  \
    } while (0)

static int lock(int fd, int cmd, int type, off_t start, off_t n) {
    struct flock f = {.l_type = type, .l_whence = SEEK_SET, .l_start = start, .l_len = n};
    return fcntl(fd, cmd, &f);
}

// Runs `body` in a child and requires it to finish cleanly.
#define CHILD(...)                                          \
    do {                                                    \
        pid_t p_ = fork();                                  \
        OK(p_ >= 0);                                        \
        if (p_ == 0) {                                      \
            __VA_ARGS__;                                    \
            _exit(0);                                       \
        }                                                   \
        int s_;                                             \
        OK(waitpid(p_, &s_, 0) == p_ && s_ == 0);           \
    } while (0)

static int open_file(const char *path) {
    int fd = open(path, O_RDWR | O_CREAT, 0644);
    OK(fd >= 0);
    return fd;
}

static void noop(int s) { (void)s; }

static void run_tests(const char *file, const char *other) {
    int fd = open_file(file), b = open_file(other);
    pid_t parent = getpid();

    // POSIX: per process; the child does not inherit and sees the conflict with the parent's pid.
    OK(lock(fd, F_SETLK, F_WRLCK, 0, 100) == 0);
    CHILD({
        OK(lock(fd, F_SETLK, F_RDLCK, 50, 10) == -1 && errno == EAGAIN);
        struct flock f = {.l_type = F_WRLCK, .l_start = 0, .l_len = 0};
        OK(fcntl(fd, F_GETLK, &f) == 0 && f.l_type == F_WRLCK && f.l_pid == parent);
        OK(f.l_start == 0 && f.l_len == 100);
        OK(lock(fd, F_SETLK, F_WRLCK, 100, 0) == 0);
    });
    // Changing the middle splits the range.
    OK(lock(fd, F_SETLK, F_RDLCK, 40, 20) == 0);
    CHILD({
        OK(lock(fd, F_SETLK, F_RDLCK, 40, 20) == 0);
        OK(lock(fd, F_SETLK, F_RDLCK, 39, 1) == -1);
        OK(lock(fd, F_SETLK, F_RDLCK, 60, 1) == -1);
    });
    // Closing any descriptor of the file releases everything the process holds.
    int another = open_file(file);
    OK(close(another) == 0);
    CHILD(OK(lock(fd, F_SETLK, F_WRLCK, 0, 0) == 0));

    // F_SETLKW waits for the other to release; a signal without SA_RESTART interrupts.
    int pipefd[2];
    char c = 0;
    OK(pipe(pipefd) == 0);
    pid_t f = fork();
    if (f == 0) {
        OK(lock(fd, F_SETLK, F_WRLCK, 0, 10) == 0);
        OK(write(pipefd[1], "x", 1) == 1);
        usleep(200000);
        _exit(0);
    }
    OK(read(pipefd[0], &c, 1) == 1);
    struct sigaction a = {.sa_handler = noop};
    sigaction(SIGALRM, &a, 0);
    ualarm(30000, 0);
    OK(lock(fd, F_SETLKW, F_WRLCK, 0, 10) == -1 && errno == EINTR);
    OK(lock(fd, F_SETLKW, F_WRLCK, 0, 10) == 0);
    OK(waitpid(f, 0, 0) == f);
    OK(lock(fd, F_SETLK, F_UNLCK, 0, 0) == 0);

    // Two processes waiting for each other: EDEADLK.
    OK(lock(fd, F_SETLK, F_WRLCK, 0, 1) == 0);
    f = fork();
    if (f == 0) {
        OK(lock(fd, F_SETLK, F_WRLCK, 1, 1) == 0);
        OK(write(pipefd[1], "x", 1) == 1);
        OK(lock(fd, F_SETLKW, F_WRLCK, 0, 1) == 0);
        _exit(0);
    }
    OK(read(pipefd[0], &c, 1) == 1);
    usleep(100000);
    OK(lock(fd, F_SETLKW, F_WRLCK, 1, 1) == -1 && errno == EDEADLK);
    OK(lock(fd, F_SETLK, F_UNLCK, 0, 1) == 0);
    int s;
    OK(waitpid(f, &s, 0) == f && s == 0);

    // OFD: belongs to the open description; the child shares it, another open conflicts.
    OK(lock(fd, F_OFD_SETLK, F_WRLCK, 0, 10) == 0);
    CHILD({
        OK(lock(fd, F_OFD_SETLK, F_WRLCK, 0, 10) == 0);
        int mine = open_file(file);
        OK(lock(mine, F_OFD_SETLK, F_RDLCK, 0, 1) == -1 && errno == EAGAIN);
        struct flock g = {.l_type = F_RDLCK, .l_len = 1};
        OK(fcntl(mine, F_OFD_GETLK, &g) == 0 && g.l_pid == -1 && g.l_len == 10);
    });
    OK(close(fd) == 0);
    fd = open_file(file);
    OK(lock(fd, F_OFD_SETLK, F_WRLCK, 0, 0) == 0);
    OK(lock(fd, F_OFD_SETLK, F_UNLCK, 0, 0) == 0);

    // flock: belongs to the description; the child holds it even after the parent closes.
    OK(flock(fd, LOCK_EX) == 0);
    CHILD({
        int mine = open_file(file);
        OK(flock(mine, LOCK_SH | LOCK_NB) == -1 && errno == EWOULDBLOCK);
    });
    int back[2];
    OK(pipe(back) == 0);
    f = fork();
    if (f == 0) {
        OK(read(back[0], &c, 1) == 1);
        _exit(0);
    }
    OK(close(fd) == 0);
    fd = open_file(file);
    OK(flock(fd, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK);
    OK(write(back[1], "x", 1) == 1);
    OK(flock(fd, LOCK_EX) == 0);
    OK(waitpid(f, 0, 0) == f);
    // flock and fcntl do not see each other.
    OK(lock(b, F_SETLK, F_WRLCK, 0, 0) == 0);
    OK(flock(b, LOCK_EX | LOCK_NB) == 0);
    // A dead process holds nothing.
    OK(flock(fd, LOCK_UN) == 0);
    f = fork();
    if (f == 0) {
        int mine = open_file(file);
        OK(flock(mine, LOCK_EX) == 0);
        OK(lock(mine, F_SETLK, F_WRLCK, 0, 0) == 0);
        OK(write(pipefd[1], "x", 1) == 1);
        pause();
    }
    OK(read(pipefd[0], &c, 1) == 1);
    OK(kill(f, SIGKILL) == 0);
    OK(waitpid(f, 0, 0) == f);
    OK(flock(fd, LOCK_EX | LOCK_NB) == 0);
    OK(lock(fd, F_SETLK, F_WRLCK, 0, 0) == 0);
    close(fd);
    close(b);
    unlink(file);
    unlink(other);
}

int main(int argc, char **argv) {
    const char *dir = argc > 1 ? argv[1] : "/tmp";
    char a[256], b[256];
    snprintf(a, sizeof a, "%s/locks-a-%d", dir, getpid());
    snprintf(b, sizeof b, "%s/locks-b-%d", dir, getpid());
    run_tests(a, b);
    puts("locks ok");
    return 0;
}
