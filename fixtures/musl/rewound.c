/* A directory is read when it is asked for: a listing that starts, the first one or after a
 * rewinddir, has what is there by then.
 * rewound DIR: a directory it may write in.
 * rewound DIR -: lists the directory, and again after each line it is given.
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
#define OK(x)                                                                  \
    do {                                                                       \
        if (!(x)) {                                                            \
            printf("line %d: %s (errno %d)\n", __LINE__, #x, errno);           \
            bad = 1;                                                           \
        }                                                                      \
    } while (0)

static void make(const char *name) {
    OK(!close(open(name, O_WRONLY | O_CREAT | O_EXCL, 0644)));
}

/* The names from here to the end, sorted, without "." and "..". */
static const char *rest(DIR *d) {
    static char text[512];
    char names[16][32];
    int n = 0;
    errno = 0;
    for (struct dirent *e; n < 16 && (e = readdir(d));) {
        struct stat s;
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, ".."))
            continue;
        OK(!fstatat(dirfd(d), e->d_name, &s, AT_SYMLINK_NOFOLLOW) && s.st_ino == e->d_ino);
        int i = n++;
        for (; i && strcmp(names[i - 1], e->d_name) > 0; i--)
            strcpy(names[i], names[i - 1]);
        snprintf(names[i], sizeof names[i], "%s", e->d_name);
    }
    OK(!errno);
    *text = 0;
    for (int i = 0; i < n; i++)
        strcat(strcat(text, i ? " " : ""), names[i]);
    return text;
}

static void is(int line, DIR *d, const char *expected) {
    const char *found = rest(d);
    if (strcmp(found, expected)) {
        printf("line %d: \"%s\" and not \"%s\"\n", line, found, expected);
        bad = 1;
    }
}
#define IS(d, expected) is(__LINE__, d, expected)

static int on_request(const char *dir) {
    char line[64];
    DIR *d = opendir(dir);
    if (!d)
        return 1;
    do {
        rewinddir(d);
        printf("[%s]\n", rest(d));
        fflush(stdout);
    } while (fgets(line, sizeof line, stdin));
    return bad;
}

int main(int argc, char **argv) {
    if (argc == 3)
        return on_request(argv[1]);
    if (argc != 2 || chdir(argv[1]))
        return 2;
    OK(!mkdir("r", 0755) && !mkdir("r/one", 0755));
    DIR *d = opendir("r");
    OK(d != 0);
    if (!d)
        return 1;
    /* Before the first reading. */
    make("r/two");
    IS(d, "one two");
    IS(d, "");

    make("r/three");
    IS(d, "");
    rewinddir(d);
    IS(d, "one three two");

    OK(!unlink("r/two") && !rename("r/three", "r/four") && !symlink("x", "r/five"));
    rewinddir(d);
    IS(d, "five four one");

    /* What another process makes. */
    pid_t child = fork();
    if (!child) {
        make("r/six");
        _exit(0);
    }
    OK(waitpid(child, 0, 0) == child);
    rewinddir(d);
    IS(d, "five four one six");

    /* The directory goes by another name, and its old one is of another. */
    OK(!rename("r", "moved") && !mkdir("r", 0755));
    make("r/not");
    rewinddir(d);
    IS(d, "five four one six");
    make("moved/seven");
    rewinddir(d);
    IS(d, "five four one seven six");

    /* Going back to a place on the way goes on from it. */
    rewinddir(d);
    long at = 0;
    char next[256] = "";
    for (int i = 0; i < 4; i++) {
        struct dirent *e = readdir(d);
        OK(e != 0);
        if (i == 2)
            at = telldir(d);
        if (i == 3 && e)
            strcpy(next, e->d_name);
    }
    seekdir(d, at);
    struct dirent *e = readdir(d);
    OK(e && !strcmp(e->d_name, next));

    /* One that is gone has nothing. */
    DIR *gone = opendir("r/not/.."), *empty;
    OK(!gone && errno == ENOTDIR);
    OK(!mkdir("empty", 0755) && (empty = opendir("empty")) && !rmdir("empty"));
    OK(!readdir(empty));
    closedir(d);

    /* The descriptors of this process. */
    d = opendir("/proc/self/fd");
    int before = 0, after = 0;
    while (readdir(d))
        before++;
    int fd = dup(0);
    rewinddir(d);
    while (readdir(d))
        after++;
    OK(after == before + 1);
    close(fd);
    closedir(d);
    puts(bad ? "rewound failed" : "rewound ok");
    return bad;
}
