// Processes that use one name at the same moment. Eight of them create a file with O_APPEND and
// write to it: nothing is lost. Eight ask for a name nobody has with O_EXCL, mkdir, symlink and
// link: one gets it. One replaces a file by `rename` while another opens it: it is always there.
// Usage: append [FOLDER] [ROUNDS]
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

enum { PROCS = 8, WRITES = 20 };

int main(int argc, char **argv) {
    const char *dir = argc > 1 ? argv[1] : "/tmp";
    int rounds = argc > 2 ? atoi(argv[2]) : 100;
    int lost = 0, failed = 0, twice[4] = {0};
    if (chdir(dir)) return 1;
    close(open("src", O_CREAT | O_WRONLY, 0644));
    for (int r = 0; r < rounds; r++) {
        int go[2];
        if (pipe(go)) return 1;
        for (int i = 0; i < PROCS; i++) {
            if (fork() == 0) {
                char c;
                int won = 0, bad = 0;
                close(go[1]);
                read(go[0], &c, 1);
                int fd = open("log", O_CREAT | O_APPEND | O_WRONLY, 0644);
                for (int w = 0; w < WRITES; w++) bad |= write(fd, "line\n", 5) != 5;
                won |= open("excl", O_CREAT | O_EXCL | O_WRONLY, 0644) >= 0;
                won |= (mkdir("dir", 0755) == 0) << 1;
                won |= (symlink("src", "sym") == 0) << 2;
                won |= (link("src", "hard") == 0) << 3;
                _exit(bad << 4 | won);
            }
        }
        close(go[0]);
        close(go[1]);
        int winners[4] = {0};
        for (int i = 0; i < PROCS; i++) {
            int status = 0;
            wait(&status);
            int code = WIFEXITED(status) ? WEXITSTATUS(status) : 16;
            failed += code >> 4;
            for (int k = 0; k < 4; k++) winners[k] += code >> k & 1;
        }
        for (int k = 0; k < 4; k++) twice[k] += winners[k] != 1;
        struct stat st = {0};
        stat("log", &st);
        lost += st.st_size != PROCS * WRITES * 5;
        unlink("log");
        unlink("excl");
        rmdir("dir");
        unlink("sym");
        unlink("hard");
    }
    int gone = 0, status = 0;
    pid_t pid = fork();
    if (pid == 0) {
        for (int i = 0; i < rounds * 20; i++) {
            close(open("new", O_CREAT | O_WRONLY, 0644));
            if (rename("new", "src")) _exit(1);
        }
        _exit(0);
    }
    while (waitpid(pid, &status, WNOHANG) == 0) {
        int fd = open("src", O_RDONLY);
        gone += fd < 0;
        close(fd);
    }
    unlink("src");
    printf("lost=%d failed=%d excl=%d mkdir=%d symlink=%d link=%d gone=%d rename=%d\n", lost,
           failed, twice[0], twice[1], twice[2], twice[3], gone, status);
    return 0;
}
