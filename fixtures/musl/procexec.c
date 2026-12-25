// A process started by `exec`, whose parent is outside the container: "wait" is the first process of
// the container and "parent" the one that comes from outside.
#include <sys/wait.h>

#include "procread.h"

// A process that came from outside the container (`exec`) has no parent in it: PPid 0, also to
// the others, while its children are its own and their orphans go to the first process.
static void parent(void) {
    const char *stat = read_of(0, 0, "stat");
    int field4 = -1;
    CHECK(sscanf(strrchr(stat, ')') + 1, " %*c %d", &field4) == 1);
    printf("parent %d %d %ld\n", getppid(), field4, number(read_of(0, 0, "status"), "PPid"));
    fflush(stdout);
    pid_t self = getpid();
    int p[2];
    CHECK(pipe(p) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(getppid() == self);
        CHECK(number(read_of(self, 0, "status"), "PPid") == 0);
        pid_t middle = getpid();
        if (fork() == 0) {
            for (int i = 0; i < 500 && getppid() == middle; i++)
                usleep(10000);
            int now = getppid();
            CHECK(write(p[1], &now, sizeof now) == sizeof now);
        }
        _exit(0);
    }
    int status, orphan = -1;
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    CHECK(read(p[0], &orphan, sizeof orphan) == sizeof orphan);
    printf("orphan %d\n", orphan);
}

int main(int argc, char **argv) {
    alarm(60);
    if (argc > 1 && !strcmp(argv[1], "parent")) {
        parent();
        return 0;
    }
    puts("ready");
    fflush(stdout);
    pause();
    return 1;
}
