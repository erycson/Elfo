/* An open file with no name (O_TMPFILE) shows in no listing.
 * unlisted DIR: a directory it may write in.
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int bad;
#define OK(x)                                                                  \
    do {                                                                       \
        if (!(x)) {                                                            \
            printf("line %d: %s (errno %d)\n", __LINE__, #x, errno);           \
            bad = 1;                                                           \
        }                                                                      \
    } while (0)

/* How many names there are, but for those of before. */
static int names(const char *dir) {
    DIR *d = opendir(dir);
    int n = 0;
    if (!d)
        return -1;
    for (struct dirent *e; (e = readdir(d));) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..") || !strcmp(e->d_name, ".keep"))
            continue;
        if (strcmp(e->d_name, "seen") && strcmp(e->d_name, "folder"))
            printf("in %s: %s\n", dir, e->d_name);
        n++;
    }
    closedir(d);
    return n;
}

int main(int argc, char **argv) {
    if (argc != 2 || chdir(argv[1]))
        return 2;
    OK(!mkdir("folder", 0755));
    OK(!close(open("seen", O_WRONLY | O_CREAT | O_EXCL, 0644)));
    int top = open(".", O_TMPFILE | O_RDWR, 0644);
    int only = open(".", O_TMPFILE | O_RDWR | O_EXCL, 0644);
    int below = open("folder", O_TMPFILE | O_RDWR, 0644);
    OK(top >= 0 && only >= 0 && below >= 0);
    OK(write(top, "x", 1) == 1 && write(only, "x", 1) == 1 && write(below, "x", 1) == 1);
    OK(names(".") == 2);
    OK(names(argv[1]) == 2);
    OK(names("folder") == 0);
    OK(names("folder/..") == 2);
    close(top);
    close(only);
    close(below);
    OK(names(".") == 2);
    OK(!rmdir("folder"));
    puts(bad ? "unlisted failed" : "unlisted ok");
    return bad;
}
