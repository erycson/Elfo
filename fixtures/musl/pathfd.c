// O_PATH descriptors and the calls that reach them through /proc/self/fd/N, inside the
// directory given in argv[1] (empty at the start). This is how glibc and musl implement
// fchmodat(AT_SYMLINK_NOFOLLOW), which GNU tar uses on the directories it extracts.
// Prints only the checks that fail; the last line is "end <failures>".
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <unistd.h>

static int failures;

#define OK(c)                                                             \
    do {                                                                  \
        if (!(c)) {                                                       \
            printf("failed line %d: %s (errno %d)\n", __LINE__, #c, errno); \
            failures++;                                                     \
        }                                                                 \
    } while (0)
#define ERR(call, e)                      \
    do {                                  \
        errno = 0;                        \
        OK((call) == -1 && errno == (e)); \
    } while (0)

static int chmod2(int dir, const char *path, mode_t mode, int flags) {
    return syscall(452, dir, path, mode, flags);
}

static int mode_of(const char *path) {
    struct stat s;
    return lstat(path, &s) ? -1 : (int)(s.st_mode & 07777);
}

static char proc[64];
static const char *self_fd(int fd) {
    snprintf(proc, sizeof proc, "/proc/self/fd/%d", fd);
    return proc;
}

// The sequence of the C libraries, one call at a time, on an existing name.
static void through_proc(const char *name, mode_t type) {
    struct stat s;
    int fd = openat(AT_FDCWD, name, O_PATH | O_NOFOLLOW | O_CLOEXEC);
    OK(fd >= 0);
    OK(fstatat(fd, "", &s, AT_EMPTY_PATH) == 0 && (s.st_mode & S_IFMT) == type);
    OK(stat(self_fd(fd), &s) == 0 && (s.st_mode & S_IFMT) == type);
    OK(chmod(self_fd(fd), 0751) == 0 && mode_of(name) == 0751);
    OK(chown(self_fd(fd), 5, 6) == 0);
    OK(lstat(name, &s) == 0 && s.st_uid == 5 && s.st_gid == 6);
    struct timespec t[2] = {{1000, 0}, {2000, 0}};
    OK(utimensat(AT_FDCWD, self_fd(fd), t, 0) == 0);
    OK(lstat(name, &s) == 0 && s.st_mtime == 2000);
    OK(chmod2(fd, "", 0750, AT_EMPTY_PATH) == 0 && mode_of(name) == 0750);
    OK(fchownat(fd, "", 7, 8, AT_EMPTY_PATH) == 0);
    OK(lstat(name, &s) == 0 && s.st_uid == 7 && s.st_gid == 8);
    t[1].tv_sec = 3000;
    OK(utimensat(fd, "", t, AT_EMPTY_PATH) == 0);
    OK(lstat(name, &s) == 0 && s.st_mtime == 3000);
    OK(close(fd) == 0);
    ERR(chmod(self_fd(fd), 0700), ENOENT);

    OK(fchmodat(AT_FDCWD, name, 0775, AT_SYMLINK_NOFOLLOW) == 0 && mode_of(name) == 0775);
    OK(chmod2(AT_FDCWD, name, 0705, AT_SYMLINK_NOFOLLOW) == 0 && mode_of(name) == 0705);
    OK(chmod2(AT_FDCWD, name, 0700, 0) == 0 && mode_of(name) == 0700);
    ERR(chmod2(AT_FDCWD, name, 0700, 0x8000), EINVAL);
    ERR(fchownat(AT_FDCWD, name, 0, 0, 0x8000), EINVAL);
}

// A symbolic link is changed itself, never its target.
static void on_link(void) {
    struct stat s;
    char buf[16] = {0};
    OK(symlink("file", "link") == 0);
    OK(chmod("file", 0640) == 0);

    int fd = open("link", O_PATH | O_NOFOLLOW);
    OK(fd >= 0);
    OK(fstat(fd, &s) == 0 && S_ISLNK(s.st_mode));
    OK(fstatat(fd, "", &s, AT_EMPTY_PATH) == 0 && S_ISLNK(s.st_mode));
    OK(readlinkat(fd, "", buf, sizeof buf - 1) == 4);
    ERR(read(fd, buf, 1), EBADF);
    // The raw call: musl's fchmod retries through /proc on EBADF.
    ERR(syscall(SYS_fchmod, fd, 0777), EBADF);
    ERR(chmod(self_fd(fd), 0777), EOPNOTSUPP);
    ERR(chmod2(fd, "", 0777, AT_EMPTY_PATH), EOPNOTSUPP);
    OK(fchownat(fd, "", 9, 10, AT_EMPTY_PATH) == 0);
    OK(lstat("link", &s) == 0 && s.st_uid == 9 && s.st_gid == 10);
    OK(close(fd) == 0);

    ERR(fchmodat(AT_FDCWD, "link", 0777, AT_SYMLINK_NOFOLLOW), EOPNOTSUPP);
    ERR(chmod2(AT_FDCWD, "link", 0777, AT_SYMLINK_NOFOLLOW), EOPNOTSUPP);
    OK(lchown("link", 11, 12) == 0);
    OK(lstat("link", &s) == 0 && s.st_uid == 11 && s.st_gid == 12);
    struct timespec t[2] = {{1000, 0}, {4000, 0}};
    OK(utimensat(AT_FDCWD, "link", t, AT_SYMLINK_NOFOLLOW) == 0);
    OK(lstat("link", &s) == 0 && s.st_mtime == 4000);
    // None of that reached the target.
    OK(stat("file", &s) == 0 && s.st_uid != 11 && s.st_mtime != 4000);
    OK((s.st_mode & 07777) == 0640);
    OK(chmod2(AT_FDCWD, "link", 0604, 0) == 0 && mode_of("file") == 0604);
}

// An O_PATH open of a FIFO does not wait for the other end.
static void on_fifo(void) {
    struct stat s;
    OK(mkfifo("fifo", 0600) == 0);
    int fd = open("fifo", O_PATH | O_NOFOLLOW);
    OK(fd >= 0);
    OK(fstat(fd, &s) == 0 && S_ISFIFO(s.st_mode));
    OK(chmod(self_fd(fd), 0640) == 0 && mode_of("fifo") == 0640);
    OK(close(fd) == 0);
    OK(fchmodat(AT_FDCWD, "fifo", 0660, AT_SYMLINK_NOFOLLOW) == 0 && mode_of("fifo") == 0660);
}

// The owner of a file with no permission bits gets them back the same way.
static void as_user(void) {
    OK(mkdir("user", 0777) == 0 && chmod("user", 0777) == 0);
    OK(setgid(1000) == 0 && setuid(1000) == 0);
    int fd = open("user/f", O_WRONLY | O_CREAT, 0);
    OK(fd >= 0 && close(fd) == 0);
    OK(fchmodat(AT_FDCWD, "user/f", 0600, AT_SYMLINK_NOFOLLOW) == 0 && mode_of("user/f") == 0600);
    // Someone else's file stays as it was.
    fd = open("file", O_PATH);
    OK(fd >= 0);
    ERR(chmod(self_fd(fd), 0777), EPERM);
    ERR(chmod2(fd, "", 0777, AT_EMPTY_PATH), EPERM);
}

int main(int argc, char **argv) {
    if (argc != 2 || chdir(argv[1])) {
        return 2;
    }
    umask(0);
    OK(mkdir("dir", 0700) == 0);
    int fd = open("file", O_WRONLY | O_CREAT, 0600);
    OK(fd >= 0 && close(fd) == 0);
    through_proc("dir", S_IFDIR);
    through_proc("file", S_IFREG);
    // Relative to a directory descriptor, as tar does.
    int dir = open("dir", O_RDONLY | O_DIRECTORY);
    OK(mkdirat(dir, "sub", 0700) == 0);
    OK(fchmodat(dir, "sub", 0775, AT_SYMLINK_NOFOLLOW) == 0 && mode_of("dir/sub") == 0775);
    OK(fchownat(dir, "", 0, 0, AT_EMPTY_PATH) == 0);
    OK(fchownat(AT_FDCWD, "", 0, 0, AT_EMPTY_PATH) == 0);
    OK(close(dir) == 0);
    on_link();
    on_fifo();
    as_user();
    printf("end %d\n", failures);
    return failures != 0;
}
