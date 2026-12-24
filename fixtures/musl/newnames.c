/* A user other than root makes a name (mkdir, mknod, mkfifo, bind, symlink, link) only in a
 * folder it may write in and search, and a taken name is reported before that.
 * newnames DIR: a directory root may write in.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/un.h>
#include <unistd.h>

static int bad;
#define OK(x)                                                                  \
    do {                                                                       \
        if (!(x)) {                                                            \
            printf("line %d, %s: %s (errno %d)\n", __LINE__, in, #x, errno);   \
            bad = 1;                                                           \
        }                                                                      \
    } while (0)
#define FAILS(x, e) OK((x) == -1 && errno == (e))

static const char *in;

static int bound(const char *path) {
    struct sockaddr_un a = {AF_UNIX, {0}};
    strcpy(a.sun_path, path);
    int s = socket(AF_UNIX, SOCK_STREAM, 0);
    int r = bind(s, (struct sockaddr *)&a, sizeof a), e = errno;
    close(s);
    errno = e;
    return r;
}

static void refused(const char *folder) {
    in = folder;
    char p[64];
#define IN(name) (snprintf(p, sizeof p, "%s/%s", folder, name), p)
    FAILS(mkdir(IN("d"), 0755), EACCES);
    FAILS(mknod(IN("n"), S_IFREG | 0644, 0), EACCES);
    FAILS(mkfifo(IN("f"), 0644), EACCES);
    FAILS(mknod(IN("c"), S_IFCHR | 0644, makedev(1, 3)), EACCES);
    FAILS(bound(IN("s")), EACCES);
    FAILS(symlink("x", IN("l")), EACCES);
    FAILS(link("open/mine", IN("h")), EACCES);
    FAILS(open(IN("o"), O_WRONLY | O_CREAT, 0644), EACCES);
}

int main(int c, char **v) {
    in = "setup";
    if (c != 2 || chdir(v[1]))
        return 2;
    umask(0);
    OK(mkdir("ro", 0755) == 0 && mkdir("blind", 0666) == 0 && mkdir("open", 0777) == 0);
    OK(close(open("ro/taken", O_CREAT | O_WRONLY, 0644)) == 0);
    OK(setgid(1000) == 0 && setuid(1000) == 0);
    OK(close(open("open/mine", O_CREAT | O_WRONLY, 0644)) == 0);
    refused("ro");
    refused("blind");

    in = "taken";
    FAILS(mkdir("ro/taken", 0755), EEXIST);
    FAILS(mknod("ro/taken", S_IFREG | 0644, 0), EEXIST);
    FAILS(mkfifo("ro/taken", 0644), EEXIST);
    FAILS(bound("ro/taken"), EADDRINUSE);
    FAILS(symlink("x", "ro/taken"), EEXIST);
    FAILS(link("open/mine", "ro/taken"), EEXIST);

    in = "open";
    OK(mkdir("open/d", 0755) == 0);
    OK(mknod("open/n", S_IFREG | 0644, 0) == 0);
    OK(mkfifo("open/f", 0644) == 0);
    FAILS(mknod("open/c", S_IFCHR | 0644, makedev(1, 3)), EPERM);
    FAILS(mknod("open/dir", S_IFDIR | 0755, 0), EPERM);
    FAILS(mknod("open/odd", S_IFLNK | 0755, 0), EINVAL);
    OK(bound("open/s") == 0);
    OK(symlink("x", "open/l") == 0);
    OK(link("open/mine", "open/h") == 0);
    struct stat s;
    const char *made[] = {"open/d", "open/n", "open/f", "open/s", "open/l"};
    for (int i = 0; i < 5; i++)
        OK(lstat(made[i], &s) == 0 && s.st_uid == 1000 && s.st_gid == 1000);
    puts(bad ? "newnames failed" : "newnames ok");
    return bad;
}
