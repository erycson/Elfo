// Temp FS between fork processes: what one does the other sees, with both alive and after one exits.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(c)                                                                \
    do {                                                                        \
        if (!(c)) {                                                             \
            printf("FAILED line %d (errno %d)\n", __LINE__, errno);             \
            fflush(stdout);                                                     \
            _exit(1);                                                           \
        }                                                                       \
    } while (0)

static int to_child[2], back[2];

static void notify(int *p) { char c = 'x'; CHECK(write(p[1], &c, 1) == 1); }
static void wait_for(int *p) { char c; CHECK(read(p[0], &c, 1) == 1); }

static char *path(const char *dir, const char *name) {
    static char buf[4][512];
    static int i;
    char *b = buf[i = (i + 1) % 4];
    snprintf(b, 512, "%s/%s", dir, name);
    return b;
}

static void write_file(const char *p, const char *text) {
    int fd = open(p, O_CREAT | O_WRONLY | O_TRUNC, 0640);
    CHECK(fd >= 0);
    CHECK(write(fd, text, strlen(text)) == (ssize_t)strlen(text));
    close(fd);
}

static void check_text(const char *p, const char *text) {
    char buf[256] = {0};
    int fd = open(p, O_RDONLY);
    CHECK(fd >= 0);
    CHECK(read(fd, buf, sizeof buf - 1) == (ssize_t)strlen(text));
    CHECK(strcmp(buf, text) == 0);
    close(fd);
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    const char *d = argv[1];
    CHECK(mkdir(path(d, "tf"), 0755) == 0);
    d = strdup(path(d, "tf"));

    write_file(path(d, "before"), "from parent");
    int cursor = open(path(d, "cursor"), O_CREAT | O_RDWR, 0600);
    CHECK(cursor >= 0 && write(cursor, "ab", 2) == 2);
    // Mapped before the fork; the rest of the mapping lies beyond the end.
    int map_fd = open(path(d, "map"), O_CREAT | O_RDWR, 0600);
    CHECK(map_fd >= 0 && ftruncate(map_fd, 1 << 20) == 0);
    char *m = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, map_fd, 0);
    CHECK(m != MAP_FAILED);
    char *anon = mmap(0, 8 << 20, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    CHECK(anon != MAP_FAILED);
    anon[10] = 'p';
    CHECK(pipe(to_child) == 0 && pipe(back) == 0);

    pid_t f = fork();
    CHECK(f >= 0);
    if (f == 0) {
        check_text(path(d, "before"), "from parent");
        CHECK(anon[10] == 'p');
        anon[7 << 20] = 'f';
        // The cursor belongs to the description: what the child writes moves forward for the parent.
        CHECK(write(cursor, "cd", 2) == 2);
        m[0] = 'F';
        m[900000] = 'G';
        write_file(path(d, "new"), "from child");
        CHECK(rename(path(d, "before"), path(d, "after")) == 0);
        CHECK(mkdir(path(d, "sub"), 0700) == 0);
        CHECK(symlink("new", path(d, "shortcut")) == 0);
        CHECK(chmod(path(d, "new"), 0600) == 0);
        // Goes past one segment.
        int g = open(path(d, "big"), O_CREAT | O_WRONLY, 0600);
        CHECK(g >= 0);
        static char block[1 << 16];
        for (int i = 0; i < 80; i++) {
            memset(block, i + 1, sizeof block);
            CHECK(write(g, block, sizeof block) == sizeof block);
        }
        close(g);
        notify(back);
        wait_for(to_child);
        // The parent touched things while the child was alive.
        check_text(path(d, "reply"), "from parent, after");
        CHECK(access(path(d, "new"), F_OK) == -1 && errno == ENOENT);
        CHECK(m[1] == 'P');
        // Grandchild: sees everything and leaves something for the grandparent.
        pid_t n = fork();
        CHECK(n >= 0);
        if (n == 0) {
            check_text(path(d, "reply"), "from parent, after");
            CHECK(anon[7 << 20] == 'f' && m[1] == 'P');
            write_file(path(d, "grandchild"), "from grandchild");
            anon[5 << 20] = 'n';
            _exit(0);
        }
        int s;
        CHECK(waitpid(n, &s, 0) == n && WIFEXITED(s) && WEXITSTATUS(s) == 0);
        check_text(path(d, "grandchild"), "from grandchild");
        _exit(0);
    }

    wait_for(back);
    check_text(path(d, "new"), "from child");
    check_text(path(d, "after"), "from parent");
    CHECK(access(path(d, "before"), F_OK) == -1 && errno == ENOENT);
    CHECK(anon[7 << 20] == 'f');
    CHECK(m[0] == 'F' && m[900000] == 'G');
    CHECK(lseek(cursor, 0, SEEK_CUR) == 4);
    char four[5] = {0};
    CHECK(pread(cursor, four, 4, 0) == 4 && strcmp(four, "abcd") == 0);
    struct stat st;
    CHECK(stat(path(d, "new"), &st) == 0 && (st.st_mode & 0777) == 0600);
    CHECK(stat(path(d, "sub"), &st) == 0 && S_ISDIR(st.st_mode));
    check_text(path(d, "shortcut"), "from child");
    write_file(path(d, "reply"), "from parent, after");
    CHECK(unlink(path(d, "new")) == 0);
    m[1] = 'P';
    notify(to_child);

    int s;
    CHECK(waitpid(f, &s, 0) == f && WIFEXITED(s) && WEXITSTATUS(s) == 0);
    // The child exited: what it created is still there.
    check_text(path(d, "grandchild"), "from grandchild");
    CHECK(anon[5 << 20] == 'n' && anon[7 << 20] == 'f');
    int g = open(path(d, "big"), O_RDONLY);
    CHECK(g >= 0 && fstat(g, &st) == 0 && st.st_size == 80 << 16);
    static char block[1 << 16];
    for (int i = 0; i < 80; i++) {
        CHECK(read(g, block, sizeof block) == sizeof block);
        CHECK(block[0] == i + 1 && block[sizeof block - 1] == i + 1);
    }
    close(g);

    // Shrinking and punching holes in another process must not detach this one's mapping.
    f = fork();
    CHECK(f >= 0);
    if (f == 0) {
        CHECK(ftruncate(map_fd, 4096) == 0);
        CHECK(ftruncate(map_fd, 1 << 20) == 0);
        CHECK(pwrite(map_fd, "Z", 1, 900000) == 1);
        _exit(0);
    }
    CHECK(waitpid(f, &s, 0) == f && WEXITSTATUS(s) == 0);
    CHECK(m[0] == 'F' && m[1] == 'P' && m[900000] == 'Z');

    // Mapped beyond the end; another process extends the file and the mapping starts showing it.
    int short_fd = open(path(d, "short"), O_CREAT | O_RDWR, 0600);
    CHECK(short_fd >= 0 && ftruncate(short_fd, 10) == 0);
    char *c = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, short_fd, 0);
    CHECK(c != MAP_FAILED);
    f = fork();
    CHECK(f >= 0);
    if (f == 0) {
        CHECK(pwrite(short_fd, "far", 3, 600000) == 3);
        _exit(0);
    }
    CHECK(waitpid(f, &s, 0) == f && WEXITSTATUS(s) == 0);
    CHECK(memcmp(c + 600000, "far", 3) == 0);
    c[500000] = 'q';
    char q;
    CHECK(pread(short_fd, &q, 1, 500000) == 1 && q == 'q');
    CHECK(unlink(path(d, "short")) == 0);

    DIR *dir = opendir(d);
    CHECK(dir);
    int names = 0;
    struct dirent *e;
    while ((e = readdir(dir))) names += e->d_name[0] != '.';
    // cursor, map, after, sub, shortcut, big, reply, grandchild
    CHECK(names == 8);
    closedir(dir);
    puts("tmpfork ok");
    return 0;
}
