// What can be done with names of files that a program of Windows holds open. The test holds d/f.
// Usage: held FOLDER
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>

static int e(int r) { return r < 0 ? errno : 0; }

static void put(const char *path, const char *text) {
    int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    write(fd, text, 3);
    close(fd);
}

// Two at a time, for one line.
static const char *get(const char *path) {
    static char both[2][4];
    static int k;
    char *text = both[k++ % 2];
    int fd = open(path, O_RDONLY);
    if (fd < 0) return "-";
    text[read(fd, text, 3)] = 0;
    close(fd);
    return text;
}

int main(int argc, char **argv) {
    struct stat st;
    if (argc != 2 || chdir(argv[1])) return 2;
    put("other", "new");
    printf("over %d %s %s\n", e(rename("other", "d/f")), get("d/f"), get("other"));
    printf("rename %d %s\n", e(rename("d/f", "d/g")), get("d/f"));
    printf("folder %d %s\n", e(rename("d", "moved")), get("d/f"));
    printf("unlink %d", e(unlink("d/f")));
    printf(" there %d\n", !stat("d/f", &st));
    // The name is free at once.
    put("d/f", "two");
    printf("again %s\n", get("d/f"));
    return 0;
}
