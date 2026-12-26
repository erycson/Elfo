// The position of an open folder and of a file of /proc, which duplicates, the child of a fork and
// a process that was sent the descriptor share.
//   folderpos FOLDER...: folders to make names in, or of /proc
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

enum { FILES = 60, SOME = 200 };
struct entry {
    uint64_t ino;
    int64_t off;
    uint16_t size;
    uint8_t kind;
    char name[];
};

// What was read, by whichever process.
static struct {
    int n;
    char names[4096][40];
} *got;
static int failed;

#define CHECK(ok, ...)                                                                             \
    do {                                                                                           \
        if (!(ok)) {                                                                               \
            printf(__VA_ARGS__);                                                                   \
            printf(" (line %d, errno %d)\n", __LINE__, errno);                                     \
            fflush(stdout);                                                                        \
            failed = 1;                                                                            \
        }                                                                                          \
    } while (0)

static int some(int fd) {
    char buf[SOME] __attribute__((aligned(8)));
    int n = syscall(SYS_getdents64, fd, buf, sizeof buf);
    if (n < 0)
        perror("getdents64"), _exit(3);
    for (int at = 0; at < n;) {
        struct entry *e = (void *)(buf + at);
        int i = __atomic_fetch_add(&got->n, 1, __ATOMIC_SEQ_CST);
        if (i < 4096)
            snprintf(got->names[i], 40, "%s", e->name);
        at += e->size;
    }
    return n;
}

static void rest(int fd) {
    while (some(fd) > 0)
        ;
}

static void ended(pid_t p) {
    int st = -1;
    waitpid(p, &st, 0);
    CHECK(st == 0, "a child ended with %x", st);
}

static void send_fd(int to, int fd) {
    char c = 0, room[CMSG_SPACE(sizeof(int))] = {0};
    struct iovec v = {&c, 1};
    struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = room, .msg_controllen = sizeof room};
    struct cmsghdr *h = CMSG_FIRSTHDR(&m);
    h->cmsg_level = SOL_SOCKET;
    h->cmsg_type = SCM_RIGHTS;
    h->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(h), &fd, sizeof fd);
    if (sendmsg(to, &m, 0) != 1)
        perror("sendmsg"), _exit(4);
}

static int receive_fd(int from) {
    char c, room[CMSG_SPACE(sizeof(int))];
    struct iovec v = {&c, 1};
    struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = room, .msg_controllen = sizeof room};
    int fd = -1;
    if (recvmsg(from, &m, 0) != 1 || !CMSG_FIRSTHDR(&m))
        perror("recvmsg"), _exit(5);
    memcpy(&fd, CMSG_DATA(CMSG_FIRSTHDR(&m)), sizeof fd);
    return fd;
}

static char all[4096][40];
static int count;

static int order(const void *a, const void *b) { return strcmp(a, b); }

// Every name once, whoever read it.
static void same(const char *folder, const char *what) {
    if (got->n == count)
        qsort(got->names, count, 40, order);
    int ok = got->n == count && memcmp(got->names, all, (size_t)count * 40) == 0;
    CHECK(ok, "%s, %s: %d names of %d", folder, what, got->n, count);
    memset(got, 0, sizeof *got);
}

static void list(const char *folder) {
    int fd = open(folder, O_RDONLY | O_DIRECTORY);
    rest(fd);
    close(fd);
    count = got->n;
    memcpy(all, got->names, sizeof all);
    qsort(all, count, 40, order);
    memset(got, 0, sizeof *got);
}

static void folder(const char *path) {
    int made = strncmp(path, "/proc", 5) != 0, fd;
    char name[200];
    pid_t p;
    if (made) {
        CHECK(mkdir(path, 0755) == 0, "mkdir %s", path);
        for (int i = 0; i < FILES; i++) {
            snprintf(name, sizeof name, "%s/file%02d", path, i);
            close(open(name, O_CREAT | O_WRONLY, 0644));
        }
    }
    list(path);
    CHECK(count > (made ? FILES : 12), "%s has %d names", path, count);

    fd = open(path, O_RDONLY);
    int two = dup(fd);
    while (some(fd) > 0 && some(two) > 0)
        ;
    same(path, "dup");
    lseek(two, 0, SEEK_SET);
    rest(fd);
    same(path, "started over by the duplicate");
    close(two);
    close(fd);

    // The children read before their parent, after it and in turns.
    fd = open(path, O_RDONLY);
    for (int more = 1; more;) {
        if ((p = fork()) == 0)
            _exit(some(fd) < 0);
        ended(p);
        more = some(fd) > 0;
    }
    same(path, "fork");
    if ((p = fork()) == 0) {
        lseek(fd, 0, SEEK_SET);
        some(fd);
        _exit(0);
    }
    ended(p);
    rest(fd);
    same(path, "started over by the child");
    lseek(fd, 0, SEEK_SET);
    pid_t many[4];
    for (int i = 0; i < 4; i++)
        if ((many[i] = fork()) == 0) {
            rest(fd);
            _exit(0);
        }
    for (int i = 0; i < 4; i++)
        ended(many[i]);
    same(path, "four at once");

    int pair[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, pair);
    for (int first = 0; first < 2; first++) {
        // Opened after the fork: the child only has it from the message.
        if ((p = fork()) == 0) {
            close(fd);
            int its = receive_fd(pair[1]);
            some(its);
            char c;
            write(pair[1], "", 1);
            read(pair[1], &c, 1);
            rest(its);
            _exit(0);
        }
        close(fd);
        fd = open(path, O_RDONLY);
        if (first)
            some(fd);
        send_fd(pair[0], fd);
        char c;
        read(pair[0], &c, 1);
        some(fd);
        write(pair[0], "", 1);
        ended(p);
        CHECK(some(fd) == 0, "%s: the end was not reached", path);
        same(path, first ? "sent half way" : "sent");
    }

    close(fd);
}

static void made_since(const char *path) {
    char name[200];
    int fd = open(path, O_RDONLY);
    rest(fd);
    memset(got, 0, sizeof *got);
    pid_t p = fork();
    if (p == 0) {
        snprintf(name, sizeof name, "%s/later", path);
        close(open(name, O_CREAT | O_WRONLY, 0644));
        lseek(fd, 0, SEEK_SET);
        some(fd);
        _exit(0);
    }
    ended(p);
    rest(fd);
    strcpy(all[count++], "later");
    qsort(all, count, 40, order);
    same(path, "a name made since");
    close(fd);
}

static void file(const char *path) {
    char want[4096], buf[64];
    int fd = open(path, O_RDONLY), st;
    int n = pread(fd, want, sizeof want, 0);
    CHECK(n > 50, "%s has %d bytes", path, n);
    CHECK(read(fd, buf, 10) == 10 && !memcmp(buf, want, 10), "%s: read", path);
    pid_t p = fork();
    if (p == 0)
        _exit(read(fd, buf, 10) != 10 || memcmp(buf, want + 10, 10));
    ended(p);
    CHECK(lseek(fd, 0, SEEK_CUR) == 20, "%s: the child did not move it", path);
    int two = dup(fd);
    CHECK(read(two, buf, 10) == 10 && !memcmp(buf, want + 20, 10), "%s: dup", path);
    CHECK(read(fd, buf, 10) == 10 && !memcmp(buf, want + 30, 10), "%s: after dup", path);
    int pair[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, pair);
    if ((p = fork()) == 0) {
        close(fd);
        close(two);
        int its = receive_fd(pair[1]);
        _exit(read(its, buf, 10) != 10 || memcmp(buf, want + 40, 10) || lseek(its, 5, SEEK_SET) != 5);
    }
    send_fd(pair[0], fd);
    waitpid(p, &st, 0);
    CHECK(st == 0, "%s: sent", path);
    CHECK(read(two, buf, 10) == 10 && !memcmp(buf, want + 5, 10), "%s: seek", path);
    // Another open has its own.
    int other = open(path, O_RDONLY);
    CHECK(lseek(other, 0, SEEK_CUR) == 0, "%s: opened again", path);
}

int main(int argc, char **argv) {
    got = mmap(0, sizeof *got, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    file("/proc/version");
    file("/proc/cpuinfo");
    for (int i = 1; i < argc; i++) {
        folder(argv[i]);
        if (strncmp(argv[i], "/proc", 5))
            made_since(argv[i]);
    }
    puts(failed ? "failed" : "shared");
    return failed;
}
