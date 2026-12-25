/* A listing gives each name the inode that stat gives it.
 * numbers DIR: a directory it may write in.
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

/* Compares every name of `dir`; what is mounted on one hides the inode that is listed. */
static int compare(const char *dir) {
    struct stat own, s;
    DIR *d = opendir(dir);
    int n = 0;
    OK(d && !fstat(dirfd(d), &own));
    for (struct dirent *e; d && (e = readdir(d));) {
        /* A process may have ended since. */
        if (fstatat(dirfd(d), e->d_name, &s, AT_SYMLINK_NOFOLLOW) || s.st_dev != own.st_dev)
            continue;
        if (s.st_ino != e->d_ino) {
            printf("%s/%s: stat %llu, listed %llu\n", dir, e->d_name,
                   (unsigned long long)s.st_ino, (unsigned long long)e->d_ino);
            bad = 1;
        }
        if (!strcmp(e->d_name, "."))
            OK(e->d_ino == own.st_ino);
        n++;
    }
    if (d)
        closedir(d);
    return n;
}

int main(int argc, char **argv) {
    if (argc != 2 || chdir(argv[1]))
        return 2;
    char name[256];
    OK(!mkdir("n", 0755) && !mkdir("n/folder", 0755) && !mkdir("n/folder/deep", 0755));
    OK(!symlink("folder", "n/link") && !symlink("nowhere", "n/broken"));
    OK(!mkfifo("n/fifo", 0644));
    /* More than one read of the directory takes. */
    for (int i = 0; i < 400; i++) {
        snprintf(name, sizeof name, "n/a file with a name of some length, number %d", i);
        OK(!close(open(name, O_WRONLY | O_CREAT | O_EXCL, 0644)));
    }
    OK(!link("n/a file with a name of some length, number 7", "n/second"));
    OK(compare("n") == 407);
    OK(compare("n/folder") == 3);
    OK(!rename("n/folder/deep", "n/moved"));
    OK(compare("n") == 408);
    compare(".");
    compare("/");
    OK(compare("/proc/self") > 10);
    OK(compare("/proc/self/fd") >= 3);
    OK(compare("/proc") > 10);
    OK(compare("/dev") > 5);
    puts(bad ? "numbers failed" : "numbers ok");
    return bad;
}
