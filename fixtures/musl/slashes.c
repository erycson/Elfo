// "missing/..", a "/" at the end of a name, and "." or ".." as the last one, in the folder argv[1].
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static int failed;

#define OK(x) check((x) >= 0, __LINE__, #x)
#define ERR(e, x) check((errno = 0, (x) < 0) && errno == (e), __LINE__, #x)

static void check(int ok, int line, const char *what) {
    if (!ok) {
        printf("line %d: %s (errno %d)\n", line, what, errno);
        failed = 1;
    }
}

static int opened(const char *path, int flags) {
    int fd = open(path, flags, 0666);
    if (fd >= 0)
        close(fd);
    return fd;
}

static int bound(const char *path) {
    struct sockaddr_un a = {AF_UNIX, {0}};
    snprintf(a.sun_path, sizeof a.sun_path, "%s", path);
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    int r = bind(fd, (struct sockaddr *)&a, sizeof a);
    int e = errno;
    close(fd);
    errno = e;
    return r;
}

static int ran(const char *path) {
    char *args[] = {(char *)path, 0};
    return execv(path, args);
}

int main(int argc, char **argv) {
    struct stat s;
    char buf[64];
    if (argc < 2 || chdir(argv[1]))
        return 2;
    OK(mkdir("dir", 0755));
    OK(opened("file", O_CREAT | O_WRONLY));
    OK(chmod("file", 0755));
    OK(symlink("dir", "to_dir"));
    OK(symlink("file", "to_file"));
    OK(symlink("nothing", "dangling"));

    ERR(ENOENT, stat("missing/..", &s));
    ERR(ENOENT, stat("missing/../file", &s));
    ERR(ENOENT, stat("missing/.", &s));
    ERR(ENOENT, opened("missing/../new", O_CREAT | O_WRONLY));
    ERR(ENOENT, mkdir("missing/../new", 0755));
    ERR(ENOENT, unlink("missing/../file"));
    ERR(ENOENT, stat("dangling/..", &s));
    ERR(ENOTDIR, stat("file/..", &s));
    OK(stat("dir/../file", &s));
    OK(stat("to_dir/..", &s));
    ERR(ENOENT, lstat("new", &s));

    // A "/" at the end follows a link and asks for a folder.
    OK(lstat("to_dir/", &s) == 0 && S_ISDIR(s.st_mode));
    OK(stat("to_dir/", &s) == 0 && S_ISDIR(s.st_mode));
    OK(opened("to_dir/", O_RDONLY | O_NOFOLLOW));
    ERR(EINVAL, readlink("to_dir/", buf, sizeof buf));
    ERR(ENOTDIR, stat("file/", &s));
    ERR(ENOTDIR, stat("to_file/", &s));
    ERR(ENOTDIR, lstat("to_file/", &s));
    ERR(ENOENT, lstat("dangling/", &s));
    ERR(ENOTDIR, opened("file/", O_RDONLY));
    ERR(EISDIR, opened("new/", O_CREAT | O_WRONLY));
    ERR(ENOTDIR, access("to_file/", F_OK));
    ERR(ENOTDIR, ran("file/"));

    // New names: only mkdir takes the "/".
    ERR(ENOENT, symlink("file", "new/"));
    ERR(ENOENT, mknod("new/", S_IFREG | 0644, 0));
    ERR(ENOENT, mkfifo("new/", 0644));
    ERR(ENOENT, bound("new/"));
    ERR(ENOENT, link("file", "new/"));
    ERR(EEXIST, symlink("file", "file/"));
    ERR(EEXIST, symlink("file", "dir/"));
    ERR(EEXIST, mkfifo("file/", 0644));
    ERR(EEXIST, link("file", "dir/"));
    ERR(EEXIST, mkdir("to_dir/", 0755));
    ERR(EEXIST, mkdir("dangling/", 0755));
    ERR(ENOTDIR, link("file/", "new"));
    ERR(ENOENT, lstat("new", &s));
    OK(mkdir("made/", 0755));
    OK(rmdir("made/"));

    // Removing and renaming do not follow the link, "/" or not.
    ERR(ENOTDIR, unlink("to_dir/"));
    ERR(ENOTDIR, unlink("to_file/"));
    ERR(ENOTDIR, unlink("file/"));
    ERR(EISDIR, unlink("dir/"));
    ERR(ENOENT, unlink("new/"));
    ERR(ENOTDIR, rmdir("to_dir/"));
    ERR(ENOTDIR, rmdir("file/"));
    ERR(ENOTDIR, rename("to_dir/", "new"));
    ERR(ENOTDIR, rename("file/", "new"));
    ERR(ENOTDIR, rename("file", "new/"));
    ERR(ENOENT, rename("missing/", "new"));
    OK(lstat("to_dir", &s) == 0 && S_ISLNK(s.st_mode));
    OK(lstat("to_file", &s) == 0 && S_ISLNK(s.st_mode));

    ERR(EINVAL, rmdir("dir/."));
    ERR(ENOTEMPTY, rmdir("dir/.."));
    ERR(EISDIR, unlink("dir/."));
    ERR(EISDIR, unlink("dir/.."));
    ERR(EBUSY, rename("dir/.", "new"));
    ERR(EBUSY, rename("dir", "dir/.."));
    OK(stat("dir", &s));
    OK(rename("dir/", "moved/"));
    OK(stat("moved", &s) == 0 && S_ISDIR(s.st_mode));
    puts(failed ? "slashes failed" : "slashes ok");
    return failed;
}
