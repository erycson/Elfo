// Two containers that share the folder argv[2]: `share serve DIR` and `share connect DIR` talk
// through a FIFO, stream and datagram sockets (with SCM_RIGHTS, also of descriptors without a
// file: memfd, eventfd, timerfd) and inotify.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <poll.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/timerfd.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) \
    do { \
        if ((x) < 0) { \
            printf("line %d: %s\n", __LINE__, strerror(errno)); \
            exit(1); \
        } \
    } while (0)

static char dir[64];

static const char *at(const char *name) {
    static char path[128];
    snprintf(path, sizeof path, "%s/%s", dir, name);
    return path;
}

static socklen_t address(struct sockaddr_un *a, const char *path) {
    memset(a, 0, sizeof *a);
    a->sun_family = AF_UNIX;
    if (path[0] == '@') {
        strcpy(a->sun_path + 1, path + 1);
        return offsetof(struct sockaddr_un, sun_path) + strlen(path);
    }
    strcpy(a->sun_path, path);
    return sizeof *a;
}

static int bound(int type, const char *path) {
    struct sockaddr_un a;
    socklen_t n = address(&a, path);
    int s = socket(AF_UNIX, type, 0);
    CHECK(s);
    CHECK(bind(s, (struct sockaddr *)&a, n));
    return s;
}

static void send_fd(int s, int fd) {
    char byte = 'f', control[CMSG_SPACE(sizeof(int))] = {0};
    struct iovec iov = {&byte, 1};
    struct msghdr m = {.msg_iov = &iov, .msg_iovlen = 1, .msg_control = control,
                       .msg_controllen = sizeof control};
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = SCM_RIGHTS;
    c->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(c), &fd, sizeof fd);
    CHECK(sendmsg(s, &m, 0));
}

static int receive_fd(int s) {
    char byte, control[CMSG_SPACE(sizeof(int))];
    struct iovec iov = {&byte, 1};
    struct msghdr m = {.msg_iov = &iov, .msg_iovlen = 1, .msg_control = control,
                       .msg_controllen = sizeof control};
    CHECK(recvmsg(s, &m, 0));
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    int fd = -1;
    if (c && c->cmsg_type == SCM_RIGHTS)
        memcpy(&fd, CMSG_DATA(c), sizeof fd);
    return fd;
}

// A file of memory of the other container: writes in it, which the other sees.
static void take(int s) {
    char b[64] = {0};
    int fd = receive_fd(s);
    CHECK(fd);
    CHECK(read(fd, b, 6));
    struct stat st;
    CHECK(fstat(fd, &st));
    printf("%s, mode %o, size %ld\n", b, st.st_mode & 0777, (long)st.st_size);
    // The position is shared: this goes on from where the read stopped.
    CHECK(write(fd, "and theirs", 10));
    char *map = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    CHECK((long)map);
    map[0] = 'M';
    // Past the first segment, which the sender never saw.
    CHECK(ftruncate(fd, 9 << 20));
    CHECK(pwrite(fd, "far", 3, 8 << 20));
    CHECK(fchmod(fd, 0640));
    close(fd);
    CHECK(write(s, "done", 4));
}

// A file of memory that only this container reaches: `dir` is /dev/shm or a tmpfs.
static void give(int s, const char *dir) {
    char path[64], b[64] = {0};
    snprintf(path, sizeof path, "%s/passed", dir);
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(fd);
    CHECK(write(fd, "mine, ", 6));
    CHECK(lseek(fd, 0, SEEK_SET));
    char *map = mmap(0, 4096, PROT_READ, MAP_SHARED, fd, 0);
    CHECK((long)map);
    // A process born before the file is passed follows it too.
    int go[2];
    CHECK(pipe(go));
    pid_t child = fork();
    CHECK(child);
    if (child == 0) {
        CHECK(read(go[0], b, 1));
        int again = open(path, O_RDONLY);
        CHECK(again);
        CHECK(read(again, b, sizeof b - 1));
        printf("child reads %s\n", b);
        memset(b, 0, sizeof b);
        CHECK(pread(fd, b, 3, 8 << 20));
        printf("child reads %s\n", b);
        exit(0);
    }
    send_fd(s, fd);
    CHECK(read(s, b, 4));
    struct stat st, by_name;
    CHECK(fstat(fd, &st));
    CHECK(stat(path, &by_name));
    printf("%s: %s, mode %o, size %ld %ld, position %ld\n", dir, map, by_name.st_mode & 0777,
           (long)st.st_size, (long)by_name.st_size, (long)lseek(fd, 0, SEEK_CUR));
    CHECK(write(go[1], "g", 1));
    int status;
    CHECK(waitpid(child, &status, 0));
    CHECK(unlink(path));
    memset(b, 0, sizeof b);
    CHECK(pread(fd, b, 3, 8 << 20));
    printf("unlinked %s, %s\n", b, access(path, F_OK) ? "gone" : "there");
    close(go[0]);
    close(go[1]);
    close(fd);
}

// A message queue of the other container: the reply raises the signal it asked for.
static void take_queue(int s) {
    char b[32] = {0};
    int q = receive_fd(s);
    CHECK(q);
    unsigned prio = 0;
    CHECK(mq_receive(q, b, sizeof b, &prio));
    printf("queue %s, priority %u\n", b, prio);
    // The reply waits until the other side asked to be told of it.
    CHECK(write(s, "go", 2));
    CHECK(read(s, b, 2));
    CHECK(mq_send(q, "from the server", 16, 2));
    CHECK(mq_close(q));
}

static void give_queue(int s) {
    struct mq_attr attr = {.mq_maxmsg = 4, .mq_msgsize = 32};
    mqd_t q = mq_open("/passed", O_CREAT | O_EXCL | O_RDWR, 0600, &attr);
    CHECK(q);
    CHECK(mq_send(q, "from the client", 16, 1));
    send_fd(s, q);
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR1);
    CHECK(sigprocmask(SIG_BLOCK, &set, 0));
    char b[32] = {0};
    CHECK(read(s, b, 2));
    struct sigevent event = {.sigev_notify = SIGEV_SIGNAL, .sigev_signo = SIGUSR1};
    CHECK(mq_notify(q, &event));
    CHECK(write(s, "go", 2));
    siginfo_t info = {0};
    struct timespec long_enough = {5, 0};
    CHECK(sigtimedwait(&set, &info, &long_enough));
    printf("told, code %d\n", info.si_code);
    CHECK(mq_receive(q, b, sizeof b, 0));
    printf("queue %s\n", b);
    CHECK(mq_unlink("/passed"));
    CHECK(mq_close(q));
}

// The next event of the instance, or "quiet".
static int event_of(int in, int ms, char *name) {
    static char events[4096];
    static ssize_t got, at_byte;
    if (at_byte >= got) {
        struct pollfd p = {in, POLLIN, 0};
        if (poll(&p, 1, ms) <= 0) {
            strcpy(name, "quiet");
            return 0;
        }
        got = read(in, events, sizeof events);
        CHECK(got);
        at_byte = 0;
    }
    struct inotify_event *v = (struct inotify_event *)(events + at_byte);
    at_byte += sizeof *v + v->len;
    strcpy(name, v->len ? v->name : v->mask & IN_IGNORED ? "ignored" : "");
    return v->wd;
}

// An inotify instance of the other container, watching its own folders.
static void take_watches(int s) {
    char b[8] = {0}, name[64];
    int in = receive_fd(s);
    CHECK(in);
    CHECK(write(s, "go", 2));
    int wd = event_of(in, 5000, name);
    printf("watch %d: %s\n", wd, name);
    CHECK(inotify_rm_watch(in, wd));
    int gone = event_of(in, 5000, name);
    printf("watch %d: %s\n", gone, name);
    printf("again %s\n", inotify_rm_watch(in, wd) ? strerror(errno) : "removed");
    int mine = inotify_add_watch(in, "/scratch", IN_CREATE);
    CHECK(mine);
    CHECK(close(open("/scratch/theirs", O_CREAT | O_WRONLY, 0600)));
    int got = event_of(in, 5000, name);
    printf("watch %d: %s\n", got, name);
    CHECK(write(s, "go", 2));
    CHECK(read(s, b, 2));
    event_of(in, 200, name);
    printf("then %s\n", name);
    close(in);
    CHECK(write(s, "go", 2));
}

static void give_watches(int s) {
    char b[8] = {0};
    int in = inotify_init1(0);
    CHECK(in);
    CHECK(inotify_add_watch(in, "/scratch", IN_CREATE));
    CHECK(inotify_add_watch(in, "/dev/shm", IN_CREATE));
    send_fd(s, in);
    close(in);
    CHECK(read(s, b, 2));
    CHECK(close(open("/scratch/one", O_CREAT | O_WRONLY, 0600)));
    CHECK(read(s, b, 2));
    // Its watch here is gone.
    CHECK(close(open("/scratch/two", O_CREAT | O_WRONLY, 0600)));
    CHECK(write(s, "go", 2));
    CHECK(read(s, b, 2));
    // And the instance too, with one watch left.
    CHECK(close(open("/dev/shm/after", O_CREAT | O_WRONLY, 0600)));
    printf("watched\n");
}

// A file only the other container reaches, as one of a volume of NFS: `share take DIR` receives
// it and `share give DIR FILE` sends it.
static void take_file(void) {
    char b[64] = {0};
    int stream = bound(SOCK_STREAM, at("files"));
    CHECK(listen(stream, 1));
    int s = accept(stream, 0, 0);
    CHECK(s);
    int fd = receive_fd(s);
    CHECK(fd);
    CHECK(read(fd, b, 6));
    struct stat st;
    CHECK(fstat(fd, &st));
    printf("%s, size %ld\n", b, (long)st.st_size);
    // The position is shared: this goes on from where the read stopped.
    CHECK(write(fd, "and theirs", 10));
    CHECK(fsync(fd));
    struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    CHECK(fcntl(fd, F_SETLK, &lock));
    char *map = mmap(0, 4096, PROT_READ, MAP_SHARED, fd, 0);
    CHECK((long)map);
    printf("mapped %.16s\n", map);
    close(fd);
    CHECK(write(s, "done", 4));
}

static void give_file(const char *file) {
    char b[64] = {0};
    struct sockaddr_un a;
    socklen_t n = address(&a, at("files"));
    int s = socket(AF_UNIX, SOCK_STREAM, 0);
    for (int i = 0; connect(s, (struct sockaddr *)&a, n); i++) {
        if (i > 1000) {
            printf("nobody there\n");
            exit(1);
        }
        usleep(10000);
    }
    int fd = open(file, O_CREAT | O_TRUNC | O_RDWR, 0600);
    CHECK(fd);
    CHECK(write(fd, "mine, ", 6));
    CHECK(lseek(fd, 0, SEEK_SET));
    send_fd(s, fd);
    CHECK(read(s, b, 4));
    memset(b, 0, sizeof b);
    CHECK(pread(fd, b, sizeof b - 1, 0));
    printf("%s, position %ld\n", b, (long)lseek(fd, 0, SEEK_CUR));
}

static void serve(void) {
    char b[64] = {0};
    CHECK(mkfifo(at("fifo"), 0600));
    int in = inotify_init1(0);
    CHECK(in);
    CHECK(inotify_add_watch(in, dir, IN_CREATE | IN_CLOSE_WRITE));
    int stream = bound(SOCK_STREAM, at("stream"));
    CHECK(listen(stream, 4));
    int datagram = bound(SOCK_DGRAM, at("datagram"));
    CHECK(listen(bound(SOCK_STREAM, "@elfo-share"), 1));
    CHECK(close(open(at("ready"), O_CREAT | O_WRONLY, 0600)));

    int fifo = open(at("fifo"), O_RDONLY);
    CHECK(fifo);
    CHECK(read(fifo, b, sizeof b - 1));
    printf("fifo %s\n", b);

    int peer = accept(stream, 0, 0);
    CHECK(peer);
    struct ucred cred;
    socklen_t n = sizeof cred;
    CHECK(getsockopt(peer, SOL_SOCKET, SO_PEERCRED, &cred, &n));
    printf("peer uid %u\n", cred.uid);
    memset(b, 0, sizeof b);
    CHECK(read(peer, b, 5));
    printf("stream %s\n", b);
    CHECK(write(peer, "world", 5));
    int pipe_end = receive_fd(peer);
    CHECK(pipe_end);
    CHECK(write(pipe_end, "through a pipe", 14));
    close(pipe_end);
    int file = receive_fd(peer);
    CHECK(file);
    CHECK(write(file, "through a file", 14));
    close(file);
    CHECK(write(peer, "done", 4));

    // An epoll of the other container, with the pipe it watches.
    int set = receive_fd(peer);
    CHECK(set);
    struct epoll_event e = {0};
    CHECK(epoll_wait(set, &e, 1, 5000));
    printf("epoll %llu\n", (unsigned long long)e.data.u64);
    close(set);

    take(peer);
    take(peer);
    take_queue(peer);
    take_watches(peer);

    int memory = receive_fd(peer), event = receive_fd(peer), timer = receive_fd(peer);
    int kept = receive_fd(peer);
    CHECK(memory);
    memset(b, 0, sizeof b);
    CHECK(pread(memory, b, sizeof b - 1, 0));
    printf("memfd %s\n", b);
    char *map = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, memory, 0);
    CHECK((long)map);
    strcpy(map, "answered");
    // Past the first segment, which the sender never saw.
    CHECK(ftruncate(memory, 4 << 20));
    CHECK(pwrite(memory, "grown", 5, 3 << 20));
    uint64_t fired = 0;
    CHECK(read(timer, &fired, sizeof fired));
    printf("timer %llu\n", (unsigned long long)fired);
    memset(b, 0, sizeof b);
    CHECK(pread(kept, b, sizeof b - 1, 0));
    printf("closed memfd %s\n", b);
    uint64_t five = 5;
    CHECK(write(event, &five, sizeof five));

    struct sockaddr_un from;
    socklen_t length = sizeof from;
    memset(b, 0, sizeof b);
    CHECK(recvfrom(datagram, b, sizeof b - 1, 0, (struct sockaddr *)&from, &length));
    printf("datagram %s\n", b);
    CHECK(sendto(datagram, "pong", 4, 0, (struct sockaddr *)&from, length));

    char events[4096];
    int seen = 0;
    while (seen != 3) {
        struct pollfd p = {in, POLLIN, 0};
        if (poll(&p, 1, 10000) <= 0) {
            printf("no event\n");
            exit(1);
        }
        ssize_t got = read(in, events, sizeof events);
        CHECK(got);
        for (char *e = events; e < events + got;) {
            struct inotify_event *v = (struct inotify_event *)e;
            if (v->len && !strcmp(v->name, "seen")) {
                if (v->mask & IN_CREATE)
                    seen |= 1;
                if (v->mask & IN_CLOSE_WRITE)
                    seen |= 2;
            }
            e += sizeof *v + v->len;
        }
    }
    printf("inotify\n");
}

static void connect_to(void) {
    char b[64] = {0};
    for (int i = 0; access(at("ready"), F_OK); i++) {
        if (i > 1000) {
            printf("nobody there\n");
            exit(1);
        }
        usleep(10000);
    }
    int fifo = open(at("fifo"), O_WRONLY);
    CHECK(fifo);
    CHECK(write(fifo, "written", 7));
    close(fifo);

    struct sockaddr_un a;
    socklen_t n = address(&a, "@elfo-share");
    int abstract = socket(AF_UNIX, SOCK_STREAM, 0);
    int r = connect(abstract, (struct sockaddr *)&a, n);
    printf("abstract %s\n", r == 0 ? "reached" : errno == ECONNREFUSED ? "refused" : strerror(errno));

    n = address(&a, at("stream"));
    int s = socket(AF_UNIX, SOCK_STREAM, 0);
    CHECK(connect(s, (struct sockaddr *)&a, n));
    CHECK(write(s, "hello", 5));
    CHECK(read(s, b, 5));
    printf("reply %s\n", b);
    int ends[2];
    CHECK(pipe(ends));
    send_fd(s, ends[1]);
    close(ends[1]);
    memset(b, 0, sizeof b);
    CHECK(read(ends[0], b, sizeof b - 1));
    printf("%s\n", b);
    int file = open(at("passed"), O_CREAT | O_RDWR, 0600);
    CHECK(file);
    send_fd(s, file);
    memset(b, 0, sizeof b);
    CHECK(read(s, b, 4));
    memset(b, 0, sizeof b);
    CHECK(pread(file, b, sizeof b - 1, 0));
    printf("%s\n", b);

    int watched[2], set = epoll_create1(0);
    CHECK(set);
    CHECK(pipe(watched));
    CHECK(write(watched[1], "x", 1));
    struct epoll_event e = {.events = EPOLLIN, .data.u64 = 7};
    CHECK(epoll_ctl(set, EPOLL_CTL_ADD, watched[0], &e));
    send_fd(s, set);

    give(s, "/dev/shm");
    give(s, "/scratch");
    give_queue(s);
    give_watches(s);

    int memory = memfd_create("passed", 0), event = eventfd(0, 0);
    int timer = timerfd_create(CLOCK_MONOTONIC, 0), kept = memfd_create("kept", 0);
    CHECK(memory);
    CHECK(event);
    CHECK(timer);
    CHECK(kept);
    CHECK(ftruncate(memory, 4096));
    CHECK(pwrite(memory, "in memory", 9, 0));
    char *map = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, memory, 0);
    CHECK((long)map);
    struct itimerspec soon = {.it_value = {0, 50 * 1000 * 1000}};
    CHECK(timerfd_settime(timer, 0, &soon, 0));
    CHECK(write(kept, "kept", 4));
    send_fd(s, memory);
    send_fd(s, event);
    send_fd(s, timer);
    send_fd(s, kept);
    close(kept);
    uint64_t got = 0;
    CHECK(read(event, &got, sizeof got));
    printf("eventfd %llu\n", (unsigned long long)got);
    printf("mapped %s\n", map);
    memset(b, 0, sizeof b);
    CHECK(pread(memory, b, 5, 3 << 20));
    printf("%s\n", b);

    int d = socket(AF_UNIX, SOCK_DGRAM, 0);
    struct sockaddr_un mine;
    socklen_t m = address(&mine, at("client"));
    CHECK(bind(d, (struct sockaddr *)&mine, m));
    n = address(&a, at("datagram"));
    CHECK(sendto(d, "ping", 4, 0, (struct sockaddr *)&a, n));
    memset(b, 0, sizeof b);
    CHECK(recv(d, b, sizeof b - 1, 0));
    printf("datagram %s\n", b);
    CHECK(close(open(at("seen"), O_CREAT | O_WRONLY, 0600)));
}

int main(int argc, char **argv) {
    if (argc < 3)
        return 2;
    setvbuf(stdout, 0, _IOLBF, 0);
    snprintf(dir, sizeof dir, "%s", argv[2]);
    if (!strcmp(argv[1], "take"))
        take_file();
    else if (!strcmp(argv[1], "give") && argc == 4)
        give_file(argv[3]);
    else if (!strcmp(argv[1], "serve"))
        serve();
    else
        connect_to();
    return 0;
}
