/* What a child held is released by the time wait reports its end: pipes, record locks, flock,
 * a shared mapping and the file it had open. */
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("FAILED %s at round %d\n", #x, i); exit(1); } } while (0)

static volatile sig_atomic_t chld;
static void on_chld(int s) { (void)s; chld = 1; }

int main(void) {
    signal(SIGCHLD, on_chld);
    for (int i = 0; i < 200; i++) {
        int p[2], st = 0;
        CHECK(pipe2(p, O_NONBLOCK) == 0);
        int f = open("reap.tmp", O_RDWR | O_CREAT | O_TRUNC, 0600);
        CHECK(f >= 0);
        CHECK(mkdir("reapdir", 0700) == 0);
        pid_t c = fork();
        CHECK(c >= 0);
        if (c == 0) {
            close(p[0]);
            int own = open("reap.tmp", O_RDWR);
            struct flock l = {.l_type = F_WRLCK};
            if (fcntl(own, F_SETLK, &l) || flock(own, LOCK_EX) || ftruncate(own, 4096))
                _exit(1);
            char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, own, 0);
            if (m == MAP_FAILED)
                _exit(2);
            m[0] = 'x';
            write(p[1], "y", 1);
            if (chdir("reapdir") || open("held", O_WRONLY | O_CREAT, 0600) < 0)
                _exit(3);
            _exit(7);
        }
        close(p[1]);
        CHECK(waitpid(c, &st, 0) == c);
        CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 7);
        char b[2];
        CHECK(read(p[0], b, 2) == 1 && b[0] == 'y');
        CHECK(read(p[0], b, 2) == 0);
        struct flock l = {.l_type = F_WRLCK};
        CHECK(fcntl(f, F_SETLK, &l) == 0);
        CHECK(flock(f, LOCK_EX | LOCK_NB) == 0);
        CHECK(pread(f, b, 1, 0) == 1 && b[0] == 'x');
        CHECK(ftruncate(f, 0) == 0);
        close(f);
        close(p[0]);
        CHECK(rename("reap.tmp", "reap.moved") == 0);
        CHECK(unlink("reap.moved") == 0);
        CHECK(rename("reapdir", "reapdir.moved") == 0);
        CHECK(unlink("reapdir.moved/held") == 0 && rmdir("reapdir.moved") == 0);
    }
    puts("reaped ok");
    return chld ? 0 : 1;
}
