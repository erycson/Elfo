// O_PATH descriptors and the calls that reach them through /proc/self/fd/N, inside the
// directory given in argv[1] (empty at the start). This is how glibc and musl implement
// fchmodat(AT_SYMLINK_NOFOLLOW), which GNU tar uses on the directories it extracts.
// Prints only the checks that fail; the last line is "end <failures>".
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <sys/epoll.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <sys/xattr.h>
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
    // In a sticky folder, another user's link is not followed (fs.protected_symlinks).
    OK(lchown("link", 0, 0) == 0);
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

// The calls on the file itself refuse an O_PATH descriptor; those about the name or the
// descriptor take it.
static void no_access(const char *name, int dir) {
    struct stat s;
    struct statfs fs;
    char buf[1024];
    int fd = open(name, O_PATH);
    OK(fd >= 0);
    ERR(read(fd, buf, 1), EBADF);
    ERR(write(fd, buf, 1), EBADF);
    ERR(pread(fd, buf, 1, 0), EBADF);
    ERR(pwrite(fd, buf, 1, 0), EBADF);
    struct iovec v = {buf, 1};
    ERR(readv(fd, &v, 1), EBADF);
    ERR(writev(fd, &v, 1), EBADF);
    ERR(lseek(fd, 0, SEEK_CUR), EBADF);
    ERR(ftruncate(fd, 0), EBADF);
    ERR(syscall(SYS_fallocate, fd, 0, 0L, 8L), EBADF);
    ERR(fsync(fd), EBADF);
    ERR(fdatasync(fd), EBADF);
    ERR(syscall(SYS_syncfs, fd), EBADF);
    ERR(syscall(SYS_fadvise64, fd, 0L, 0L, 0), EBADF);
    ERR(flock(fd, LOCK_SH | LOCK_NB), EBADF);
    struct flock l = {.l_type = F_RDLCK};
    ERR(fcntl(fd, F_SETLK, &l), EBADF);
    ERR(fcntl(fd, F_GETLK, &l), EBADF);
    ERR(fcntl(fd, F_SETFL, O_NONBLOCK), EBADF);
    int n;
    ERR(ioctl(fd, FIONREAD, &n), EBADF);
    ERR(ioctl(fd, FIOCLEX), EBADF);
    ERR(syscall(SYS_getdents64, fd, buf, sizeof buf), EBADF);
    OK(mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 0) == MAP_FAILED && errno == EBADF);
    OK(mmap(0, 4096, PROT_READ, MAP_SHARED, fd, 0) == MAP_FAILED && errno == EBADF);
    // The raw calls: musl retries fchmod, fchown and futimens through /proc on EBADF.
    ERR(syscall(SYS_fchmod, fd, 0777), EBADF);
    ERR(syscall(SYS_fchown, fd, 1, 2), EBADF);
    ERR(syscall(SYS_utimensat, fd, NULL, NULL, 0), EBADF);
    ERR(fsetxattr(fd, "user.a", "1", 1, 0), EBADF);
    ERR(fgetxattr(fd, "user.a", buf, sizeof buf), EBADF);
    ERR(flistxattr(fd, buf, sizeof buf), EBADF);
    ERR(fremovexattr(fd, "user.a"), EBADF);
    int ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN};
    ERR(epoll_ctl(ep, EPOLL_CTL_ADD, fd, &ev), EBADF);
    OK(close(ep) == 0);
    struct pollfd p = {fd, POLLIN | POLLOUT, 0};
    OK(poll(&p, 1, 0) == 1 && p.revents == POLLNVAL);
    // select() counts it as ready in every set it is in.
    fd_set in, out, ex;
    FD_ZERO(&in);
    FD_SET(fd, &in);
    out = ex = in;
    struct timeval none = {0, 0};
    OK(select(fd + 1, &in, &out, &ex, &none) == 3);
    OK(FD_ISSET(fd, &in) && FD_ISSET(fd, &out) && FD_ISSET(fd, &ex));

    OK(fstat(fd, &s) == 0);
    OK(fstatfs(fd, &fs) == 0);
    OK(fcntl(fd, F_GETFD) == 0 && fcntl(fd, F_SETFD, FD_CLOEXEC) == 0);
    OK(fcntl(fd, F_GETFD) == FD_CLOEXEC);
    int fl = fcntl(fd, F_GETFL);
    // musl counts O_PATH in O_ACCMODE.
    OK((fl & O_PATH) && (fl & 3) == 0);
    // A child gets it as it is.
    pid_t child = fork();
    if (child == 0) {
        _exit(!(syscall(SYS_fchmod, fd, 0777) == -1 && errno == EBADF &&
                (fcntl(fd, F_GETFL) & O_PATH)));
    }
    int status = -1;
    OK(child > 0 && waitpid(child, &status, 0) == child && status == 0);
    int copy = dup(fd);
    OK(copy >= 0);
    ERR(syscall(SYS_fchmod, copy, 0777), EBADF);
    OK(close(copy) == 0);
    if (dir) {
        int inner = openat(fd, ".", O_RDONLY | O_DIRECTORY);
        OK(inner >= 0 && close(inner) == 0);
        int back = open(".", O_RDONLY | O_DIRECTORY);
        OK(fchdir(fd) == 0 && fchdir(back) == 0 && close(back) == 0);
    } else {
        // Opened again without O_PATH it gives access.
        int again = open(self_fd(fd), O_RDWR);
        OK(again >= 0 && write(again, "ab", 2) == 2 && lseek(again, 0, SEEK_SET) == 0);
        OK(read(again, buf, 2) == 2 && ftruncate(again, 0) == 0 && close(again) == 0);
        ERR(fchdir(fd), ENOTDIR);
    }
    OK(close(fd) == 0);
}

// A descriptor opened through a symbolic link is of the target.
static void through_link(const char *name) {
    struct stat s;
    OK(symlink(name, "to") == 0);
    int fd = open("to", O_RDONLY);
    OK(fd >= 0);
    OK(fchmod(fd, 0741) == 0 && mode_of(name) == 0741);
    OK(stat(name, &s) == 0 && (s.st_mode & 07777) == 0741);
    OK(fchown(fd, 21, 22) == 0);
    OK(lstat(name, &s) == 0 && s.st_uid == 21 && s.st_gid == 22);
    OK(lstat("to", &s) == 0 && S_ISLNK(s.st_mode) && s.st_uid != 21);
    struct timespec t[2] = {{1000, 0}, {5000, 0}};
    OK(futimens(fd, t) == 0);
    OK(lstat(name, &s) == 0 && s.st_mtime == 5000);
    OK(lstat("to", &s) == 0 && s.st_mtime != 5000);
    OK(close(fd) == 0);
    OK(unlink("to") == 0);
    OK(chown(name, 0, 0) == 0);
}

// Extended attributes through /proc/self/fd/N answer as by name: there are none, and the
// filesystems take none (EOPNOTSUPP), as Linux's without the feature.
static void xattr_through_proc(const char *name) {
    char buf[64];
    int fd = open(name, O_PATH);
    OK(fd >= 0);
    ERR(setxattr(self_fd(fd), "user.p", "12", 2, 0), EOPNOTSUPP);
    ERR(getxattr(self_fd(fd), "user.p", buf, sizeof buf), ENODATA);
    OK(listxattr(self_fd(fd), buf, sizeof buf) == 0);
    ERR(removexattr(self_fd(fd), "user.p"), EOPNOTSUPP);
    OK(close(fd) == 0);
    ERR(getxattr(self_fd(fd), "user.p", buf, sizeof buf), ENOENT);
}

// /proc/self/fd/N in the middle of a path.
static void in_the_middle(void) {
    struct stat s;
    char a[96], b[96];
    OK(mkdir("mid", 0700) == 0 && mkdir("mid/sub", 0700) == 0);
    int flags[] = {O_PATH, O_RDONLY | O_DIRECTORY};
    for (int i = 0; i < 2; i++) {
        int fd = open("mid", flags[i]);
        OK(fd >= 0);
        snprintf(a, sizeof a, "/proc/self/fd/%d/sub/file", fd);
        snprintf(b, sizeof b, "/proc/self/fd/%d/sub/moved", fd);
        int f = open(a, O_WRONLY | O_CREAT, 0600);
        OK(f >= 0 && write(f, "x", 1) == 1 && close(f) == 0);
        OK(stat("mid/sub/file", &s) == 0 && s.st_size == 1);
        OK(chmod(a, 0640) == 0 && mode_of("mid/sub/file") == 0640);
        OK(rename(a, b) == 0 && stat("mid/sub/moved", &s) == 0);
        OK(unlink(b) == 0);
        ERR(stat("mid/sub/moved", &s), ENOENT);
        snprintf(a, sizeof a, "/proc/self/fd/%d/sub/dir", fd);
        OK(mkdir(a, 0700) == 0 && rmdir(a) == 0);
        OK(close(fd) == 0);
        ERR(stat(a, &s), ENOENT);
    }
    int fd = open("file", O_PATH);
    snprintf(a, sizeof a, "/proc/self/fd/%d/x", fd);
    // Nothing is under a file (the errno is that of the same path by name).
    errno = 0;
    OK(open(a, O_RDONLY) == -1);
    int by_path = errno;
    ERR(open("file/x", O_RDONLY), by_path);
    OK(close(fd) == 0);
}

static int same_file(const char *a, const char *b) {
    struct stat x, y;
    return !lstat(a, &x) && !lstat(b, &y) && x.st_ino == y.st_ino && x.st_dev == y.st_dev;
}

// The two ways of giving a name to the file of a descriptor.
static void link_from_descriptor(void) {
    struct stat s;
    int fd = open("file", O_PATH);
    OK(fd >= 0);
    OK(linkat(AT_FDCWD, self_fd(fd), AT_FDCWD, "hard1", AT_SYMLINK_FOLLOW) == 0);
    OK(same_file("file", "hard1") && lstat("hard1", &s) == 0 && S_ISREG(s.st_mode));
    OK(linkat(fd, "", AT_FDCWD, "hard2", AT_EMPTY_PATH) == 0);
    OK(same_file("file", "hard2"));
    // Without following, it is the link in /proc that would be linked, on another filesystem.
    ERR(linkat(AT_FDCWD, self_fd(fd), AT_FDCWD, "hard3", 0), EXDEV);
    OK(close(fd) == 0);
    fd = open("file", O_RDONLY);
    OK(linkat(fd, "", AT_FDCWD, "hard3", AT_EMPTY_PATH) == 0 && same_file("file", "hard3"));
    OK(close(fd) == 0);
    OK(unlink("hard1") == 0 && unlink("hard2") == 0 && unlink("hard3") == 0);
    fd = open("dir", O_PATH);
    ERR(linkat(fd, "", AT_FDCWD, "hard1", AT_EMPTY_PATH), EPERM);
    ERR(linkat(AT_FDCWD, self_fd(fd), AT_FDCWD, "hard1", AT_SYMLINK_FOLLOW), EPERM);
    OK(close(fd) == 0);
    ERR(linkat(AT_FDCWD, "file", AT_FDCWD, "hard1", 0x8000), EINVAL);
}

// F_GETFL keeps the flags an O_PATH open takes, and no other.
static void flags_of_o_path(void) {
    OK(symlink("file", "flags") == 0);
    struct {
        const char *name;
        int flags;
    } opens[] = {{"file", 0},
                 {"file", O_NOFOLLOW},
                 {"dir", O_DIRECTORY},
                 {"dir", O_DIRECTORY | O_NOFOLLOW},
                 {"flags", O_NOFOLLOW}};
    for (int i = 0; i < 5; i++) {
        int fd = open(opens[i].name, O_PATH | O_RDWR | O_APPEND | O_NONBLOCK | opens[i].flags);
        OK(fd >= 0);
        // musl's fcntl adds nothing: the raw call says what the kernel does.
        OK(syscall(SYS_fcntl, fd, F_GETFL) == (O_PATH | opens[i].flags));
        pid_t child = fork();
        if (child == 0) {
            _exit(syscall(SYS_fcntl, fd, F_GETFL) != (O_PATH | opens[i].flags));
        }
        int status = -1;
        OK(child > 0 && waitpid(child, &status, 0) == child && status == 0);
        OK(close(fd) == 0);
    }
    OK(unlink("flags") == 0);
}

// The owner of a file with no permission bits gets them back the same way.
static void as_user(void) {
    OK(mkdir("user", 0777) == 0 && chmod("user", 0777) == 0);
    int roots = open("file", O_PATH);
    OK(roots >= 0);
    OK(setgid(1000) == 0 && setuid(1000) == 0);
    int fd = open("user/f", O_WRONLY | O_CREAT, 0);
    OK(fd >= 0 && close(fd) == 0);
    OK(fchmodat(AT_FDCWD, "user/f", 0600, AT_SYMLINK_NOFOLLOW) == 0 && mode_of("user/f") == 0600);
    // Someone else's file stays as it was.
    fd = open("file", O_PATH);
    OK(fd >= 0);
    ERR(chmod(self_fd(fd), 0777), EPERM);
    ERR(chmod2(fd, "", 0777, AT_EMPTY_PATH), EPERM);
    // Only the credentials that opened a descriptor may name its file.
    ERR(linkat(roots, "", AT_FDCWD, "user/hard", AT_EMPTY_PATH), ENOENT);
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
    no_access("file", 0);
    no_access("dir", 1);
    through_link("file");
    through_link("dir");
    xattr_through_proc("file");
    xattr_through_proc("dir");
    in_the_middle();
    link_from_descriptor();
    flags_of_o_path();
    as_user();
    printf("end %d\n", failures);
    return failures != 0;
}
