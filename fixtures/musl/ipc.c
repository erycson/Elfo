// Fixture: the objects of an IPC namespace. `ipc make` creates them and waits for the answer;
// `ipc use` (in another container) reads them and answers.
#include <fcntl.h>
#include <mqueue.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/msg.h>
#include <sys/sem.h>
#include <sys/shm.h>
#include <sys/stat.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { perror(#x); return 1; } } while (0)

struct msg { long type; char text[32]; };

int main(int argc, char **argv) {
    int make = argc > 1 && !strcmp(argv[1], "make");
    int flags = make ? IPC_CREAT | 0600 : 0600;
    int shm = shmget(77, 1 << 16, flags);
    int sem = semget(77, 1, flags);
    int q = msgget(77, flags);
    CHECK(shm >= 0 && sem >= 0 && q >= 0);
    char *mem = shmat(shm, 0, 0);
    CHECK(mem != (char *)-1);
    struct mq_attr attr = { .mq_maxmsg = 4, .mq_msgsize = 32 };
    mqd_t mq = mq_open("/q77", O_RDWR | (make ? O_CREAT : 0), 0600, &attr);
    CHECK(mq != (mqd_t)-1);
    int fd = shm_open("/posix77", O_RDWR | (make ? O_CREAT : 0), 0600);
    CHECK(fd >= 0);
    if (make)
        CHECK(ftruncate(fd, 4096) == 0);
    char *file = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    CHECK(file != MAP_FAILED);
    struct sembuf down = { 0, -1, 0 }, up = { 0, 1, 0 };
    if (make) {
        strcpy(mem, "from-sysv");
        strcpy(file, "from-posix");
        struct msg m = { 1, "from-msg" };
        CHECK(msgsnd(q, &m, sizeof m.text, 0) == 0);
        CHECK(mq_send(mq, "from-mq", 8, 0) == 0);
        puts("ready");
        fflush(stdout);
        CHECK(semop(sem, &down, 1) == 0);
        printf("answer %s %s\n", mem, file);
        return 0;
    }
    struct msg m;
    CHECK(msgrcv(q, &m, sizeof m.text, 0, 0) > 0);
    char got[32];
    CHECK(mq_receive(mq, got, sizeof got, 0) == 8);
    printf("%s %s %s %s\n", mem, file, m.text, got);
    strcpy(mem, "back-sysv");
    strcpy(file, "back-posix");
    CHECK(semop(sem, &up, 1) == 0);
    return 0;
}
