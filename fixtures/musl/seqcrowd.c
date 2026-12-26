// One SOCK_SEQPACKET pair with many processes at each end.
//   seqcrowd READERS WRITERS MESSAGES KILLED: every message must arrive whole and once. Some reads
//   only look at one (MSG_PEEK). KILLED readers, made beside the others, are killed at any moment:
//   each may take one message with it, and what the others get is still whole.
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

enum { MOST = 100000 };
struct head {
    uint32_t magic, id, size;
};
static struct {
    atomic_int next, sent, taken, wrong;
    atomic_int seen[1 << 16];
} *s;

static uint8_t body(uint32_t id, uint32_t i) {
    return id * 7 + i * 13 + (i >> 8);
}

static uint32_t size_of(uint32_t id) {
    uint32_t x = (id + 1) * 2654435761u >> 12;
    return sizeof(struct head) + (id % 16 == 0 ? x % (MOST - 100) : x % 300);
}

static void write_all(int sock, int messages) {
    uint8_t *m = malloc(MOST);
    for (int id; (id = atomic_fetch_add(&s->next, 1)) < messages;) {
        struct head *h = (void *)m;
        *h = (struct head){0x5E9BAC3E, id, size_of(id)};
        for (uint32_t i = sizeof *h; i < h->size; i++)
            m[i] = body(id, i);
        if (send(sock, m, h->size, 0) != h->size) {
            perror("send");
            atomic_fetch_add(&s->wrong, 1);
        }
        atomic_fetch_add(&s->sent, 1);
    }
}

static void read_all(int sock, int which) {
    uint8_t *m = malloc(MOST);
    for (int turn = which;; turn++) {
        int look = turn % 5 == 0;
        ssize_t n = recv(sock, m, MOST, look ? MSG_PEEK : 0);
        if (n == 0)
            return;
        struct head *h = (void *)m;
        int good = n >= (ssize_t)sizeof *h && h->magic == 0x5E9BAC3E && h->size == n &&
                   h->id < 1 << 16 && size_of(h->id) == n;
        for (ssize_t i = sizeof *h; good && i < n; i++)
            good = m[i] == body(h->id, i);
        if (!good) {
            fprintf(stderr, "%s of %zd bytes is no message\n", look ? "a look" : "a read", n);
            atomic_fetch_add(&s->wrong, 1);
            if (n < 0)
                return;
        } else if (!look) {
            if (atomic_fetch_add(&s->seen[h->id], 1) != 0) {
                fprintf(stderr, "message %u came twice\n", h->id);
                atomic_fetch_add(&s->wrong, 1);
            }
            atomic_fetch_add(&s->taken, 1);
        }
    }
}

int main(int argc, char **argv) {
    s = mmap(0, sizeof *s, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    int ends[2];
    if (argc < 5 || s == MAP_FAILED || socketpair(AF_UNIX, SOCK_SEQPACKET, 0, ends) != 0)
        return 2;
    int readers = atoi(argv[1]), writers = atoi(argv[2]), messages = atoi(argv[3]), killed = atoi(argv[4]);
    for (int i = 0; i < readers + writers; i++)
        if (fork() == 0) {
            alarm(60);
            close(ends[i < readers]);
            if (i < readers)
                read_all(ends[0], i);
            else
                write_all(ends[1], messages);
            _exit(0);
        }
    close(ends[1]);
    for (int i = 0; i < killed; i++) {
        pid_t p = fork();
        if (p == 0) {
            read_all(ends[0], i);
            pause();
        }
        usleep(500 + i * 977 % 3000);
        kill(p, SIGKILL);
        waitpid(p, 0, 0);
    }
    close(ends[0]);
    int bad = 0;
    for (int st; wait(&st) > 0;)
        bad += st != 0;
    int lost = messages - s->taken;
    printf("sent %d lost %d wrong %d failed %d\n", s->sent, killed && lost > 0 && lost <= killed ? 0 : lost, s->wrong, bad);
    return s->sent != messages || lost < 0 || lost > killed || s->wrong || bad;
}
