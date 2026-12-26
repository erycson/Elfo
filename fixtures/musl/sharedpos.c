// The position of one open file description used by many processes (`f_pos_lock` of Linux).
//   sharedpos FILE PROCESSES RECORDS
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

enum { SIZE = 96 };
struct record {
    uint32_t id, rest[SIZE / 4 - 1];
};
static struct {
    atomic_int next, wrong, stop;
    atomic_int seen[1 << 16];
} *s;
static int records, processes;
static const char *path;

static void fill(struct record *r, uint32_t id) {
    r->id = id;
    for (uint32_t i = 0; i < SIZE / 4 - 1; i++)
        r->rest[i] = id * 31 + i;
}

static int good(const struct record *r) {
    struct record want;
    fill(&want, r->id);
    return r->id < (uint32_t)records && memcmp(r, &want, SIZE) == 0;
}

static void seen(const struct record *r) {
    if (!good(r))
        atomic_fetch_add(&s->wrong, 1);
    else
        atomic_fetch_add(&s->seen[r->id], 1);
}

// Records at their place, which the others must not see the position move for.
static void beside(int fd) {
    struct record r;
    for (int i = 0; !atomic_load(&s->stop); i++) {
        int at = i * 7919 % records;
        if (pread(fd, &r, SIZE, (off_t)at * SIZE) == SIZE && records != 300 && !good(&r))
            atomic_fetch_add(&s->wrong, 1);
        if (i % 4 == 0)
            pwrite(fd, "", 0, (off_t)at * SIZE);
    }
}

static void read_all(int fd, int which) {
    struct record r[2];
    for (;;) {
        struct iovec v[3] = {{r, 10}, {(char *)r + 10, SIZE}, {(char *)r + 10 + SIZE, SIZE - 10}};
        ssize_t n = which % 2 ? readv(fd, v, 3) : read(fd, r, SIZE);
        if (n <= 0)
            return;
        for (ssize_t i = 0; i < n / SIZE; i++)
            seen(&r[i]);
        if (n % SIZE)
            atomic_fetch_add(&s->wrong, 1);
    }
}

static void write_all(int fd, int which) {
    struct record r;
    for (int id; (id = atomic_fetch_add(&s->next, 1)) < records;) {
        fill(&r, id);
        struct iovec v[3] = {{&r, 10}, {(char *)&r + 10, 50}, {(char *)&r + 60, SIZE - 60}};
        if ((which % 2 ? writev(fd, v, 3) : write(fd, &r, SIZE)) != SIZE)
            atomic_fetch_add(&s->wrong, 1);
    }
}

// Vectors too large to go through one buffer.
enum { LARGE = 90000 };
static void large(int fd, int reading) {
    uint32_t *m = malloc(LARGE);
    struct iovec v[2] = {{m, 40000}, {(char *)m + 40000, LARGE - 40000}};
    for (;;) {
        int id = reading ? 0 : atomic_fetch_add(&s->next, 1);
        if (id >= 300)
            return;
        for (int i = 0; !reading && i < LARGE / 4; i++)
            m[i] = id;
        ssize_t n = reading ? readv(fd, v, 2) : writev(fd, v, 2);
        if (n == 0)
            return;
        int bad = n != LARGE || m[0] >= 300;
        for (int i = 0; !bad && i < LARGE / 4; i++)
            bad = m[i] != m[0];
        atomic_fetch_add(bad ? &s->wrong : &s->seen[m[0]], 1);
    }
}

static void large_write(int fd, int which) {
    (void)which;
    large(fd, 0);
}

static void large_read(int fd, int which) {
    (void)which;
    large(fd, 1);
}

static void seek_all(int fd, int which) {
    (void)which;
    for (int i = 0; i < records; i++)
        lseek(fd, 3, SEEK_CUR);
}

// `what` in every process at once, with others that use the description at given places.
static void crowd(int fd, void (*what)(int, int)) {
    atomic_store(&s->stop, 0);
    pid_t side[2];
    for (int i = 0; i < 2; i++)
        if ((side[i] = fork()) == 0) {
            beside(fd);
            _exit(0);
        }
    for (int i = 0; i < processes; i++)
        if (fork() == 0) {
            what(fd, i);
            _exit(0);
        }
    for (int i = 0; i < processes; i++)
        wait(0);
    atomic_store(&s->stop, 1);
    while (wait(0) > 0)
        ;
}

static void once_each(const char *what) {
    int missing = 0, twice = 0;
    for (int i = 0; i < records; i++) {
        missing += s->seen[i] == 0;
        twice += s->seen[i] > 1;
        s->seen[i] = 0;
    }
    printf("%s: missing %d twice %d wrong %d\n", what, missing, twice, atomic_exchange(&s->wrong, 0));
    fflush(stdout);
}

static int passed(int fd) {
    int pair[2], got = -1;
    char room[CMSG_SPACE(sizeof(int))] = {0}, c = 0;
    struct iovec v = {&c, 1};
    struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = room, .msg_controllen = sizeof room};
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, pair) != 0)
        return -1;
    struct cmsghdr *h = CMSG_FIRSTHDR(&m);
    h->cmsg_level = SOL_SOCKET;
    h->cmsg_type = SCM_RIGHTS;
    h->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(h), &fd, sizeof(int));
    if (sendmsg(pair[0], &m, 0) == 1 && recvmsg(pair[1], &m, 0) == 1)
        memcpy(&got, CMSG_DATA(CMSG_FIRSTHDR(&m)), sizeof(int));
    close(pair[0]);
    close(pair[1]);
    return got;
}

static void *look(void *arg) {
    beside(*(int *)arg);
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 4)
        return 2;
    path = argv[1], processes = atoi(argv[2]), records = atoi(argv[3]);
    s = mmap(0, sizeof *s, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0 || s == MAP_FAILED || records > 1 << 16)
        return 2;
    struct record r;

    crowd(fd, write_all);
    printf("written %lld of %lld\n", (long long)lseek(fd, 0, SEEK_CUR), (long long)records * SIZE);
    for (int i = 0; pread(fd, &r, SIZE, (off_t)i * SIZE) == SIZE; i++)
        seen(&r);
    once_each("write");

    lseek(fd, 0, SEEK_SET);
    crowd(fd, read_all);
    once_each("read");

    lseek(fd, 0, SEEK_SET);
    crowd(fd, seek_all);
    printf("seek %lld of %lld\n", (long long)lseek(fd, 0, SEEK_CUR), 3LL * records * processes);

    // This process reads with the descriptor it got from another one, which looks on with its own.
    lseek(fd, 0, SEEK_SET);
    int pair[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, pair);
    atomic_store(&s->stop, 0);
    int other = passed(fd);
    pid_t p = fork();
    if (p == 0) {
        beside(fd);
        _exit(0);
    }
    read_all(other, 0);
    atomic_store(&s->stop, 1);
    waitpid(p, 0, 0);
    once_each("passed");

    // Children born while a thread is in the middle of a read, which none of them may wait for.
    pthread_t t;
    atomic_store(&s->stop, 0);
    pthread_create(&t, 0, look, &fd);
    int late = 0;
    for (int i = 0; i < 200; i++) {
        p = fork();
        if (p == 0) {
            alarm(5);
            _exit(pread(fd, &r, SIZE, 0) != SIZE);
        }
        int st = 1;
        waitpid(p, &st, 0);
        late += st != 0;
    }
    atomic_store(&s->stop, 1);
    pthread_join(t, 0);
    printf("beside a thread: %d late\n", late);

    // Killed in the middle of a read at a place, which leaves the position alone.
    int moved = 0;
    for (int i = 0; i < 100; i++) {
        lseek(fd, 12345, SEEK_SET);
        atomic_store(&s->stop, 0);
        p = fork();
        if (p == 0) {
            beside(fd);
            _exit(0);
        }
        usleep(300 + i * 37);
        kill(p, SIGKILL);
        waitpid(p, 0, 0);
        moved += lseek(fd, 0, SEEK_CUR) != 12345;
    }
    printf("killed: %d moved\n", moved);

    for (int append = 0; append < 2; append++) {
        int big = open(path, O_RDWR | O_TRUNC | (append ? O_APPEND : 0));
        records = 300;
        s->next = 0;
        crowd(big, large_write);
        long long end = lseek(big, 0, SEEK_CUR);
        once_each(append ? "large append" : "large write");
        lseek(big, 0, SEEK_SET);
        crowd(big, large_read);
        printf("large end %lld of %d\n", end, 300 * LARGE);
        once_each("large read");
        close(big);
    }
    unlink(path);
    return 0;
}
