// RENAME_EXCHANGE, and what is there afterwards. The test ends the loader in the middle of the
// exchange; the next run must find the names as before it or as after it.
// Usage: exchange_end folders|files|list|look FOLDER
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

static void show(const char *path) {
    char text[32] = {0};
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        printf("%s errno %d\n", path, errno);
        return;
    }
    read(fd, text, 31);
    close(fd);
    printf("%s %s\n", path, text);
}

static int order(const void *a, const void *b) { return strcmp(a, b); }

static void list(const char *path) {
    char names[16][256];
    int n = 0;
    DIR *d = opendir(path);
    for (struct dirent *e; d && n < 16 && (e = readdir(d));)
        if (e->d_name[0] != '.' || e->d_name[1] == 'e') strcpy(names[n++], e->d_name);
    if (d) closedir(d);
    qsort(names, n, sizeof names[0], order);
    printf("%s:", path);
    for (int i = 0; i < n; i++) printf(" %s", names[i]);
    printf("\n");
}

static void swap(const char *a, const char *b) {
    long r = syscall(SYS_renameat2, AT_FDCWD, a, AT_FDCWD, b, 2 /* RENAME_EXCHANGE */);
    printf("exchange %d\n", r ? errno : 0);
}

int main(int argc, char **argv) {
    if (argc != 3 || chdir(argv[2])) return 2;
    if (!strcmp(argv[1], "folders")) {
        // Open, so that it has to be moved out of the folder for the folder to move.
        if (open("a/x", O_RDONLY) < 0) return 3;
        swap("a", "b");
    } else if (!strcmp(argv[1], "files")) {
        swap("f", "g");
    } else {
        // `look` goes straight to the names; `list` reads the folder first.
        if (!strcmp(argv[1], "list")) list(".");
        show("a/x");
        show("b/x");
        show("f");
        show("g");
        list(".");
        list("a");
        list("b");
    }
    return 0;
}
