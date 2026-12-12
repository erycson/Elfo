// SysV IPC: shared memory, semaphores and message queues, between processes.
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/msg.h>
#include <sys/sem.h>
#include <sys/shm.h>
#include <sys/wait.h>
#include <unistd.h>

static int errors;
static void check(const char *name, int ok) {
    printf("%s %s", name, ok ? "ok" : "FAILED");
    if (!ok) printf(": %s", strerror(errno));
    printf("\n");
    fflush(stdout);
    errors += !ok;
}

union semun { int val; struct semid_ds *buf; unsigned short *array; };
struct message { long type; char text[64]; };

int main(void) {
    // ---- shared memory ----
    int shm = shmget(0x1234, 8192, IPC_CREAT | 0600);
    check("shmget", shm >= 0);
    check("shmget_same", shmget(0x1234, 100, 0) == shm);
    check("shmget_excl", shmget(0x1234, 100, IPC_CREAT | IPC_EXCL) == -1 && errno == EEXIST);
    check("shmget_large", shmget(0x1234, 1 << 20, 0) == -1 && errno == EINVAL);
    check("shmget_missing", shmget(0x9999, 100, 0) == -1 && errno == ENOENT);
    int *p = shmat(shm, 0, 0);
    check("shmat", p != (void *)-1);
    struct shmid_ds ds;
    check("shm_stat", shmctl(shm, IPC_STAT, &ds) == 0 && ds.shm_segsz == 8192 && ds.shm_nattch == 1);
    p[0] = 7;
    pid_t f = fork();
    if (f == 0) {
        while (p[0] != 8) usleep(1000);
        p[1] = 42;
        shmdt(p);
        _exit(0);
    }
    p[0] = 8;
    waitpid(f, 0, 0);
    check("shm_child", p[1] == 42);
    // Another attach of the same segment sees the same data.
    int *q = shmat(shm, 0, SHM_RDONLY);
    check("shm_rdonly", q != (void *)-1 && q[1] == 42);
    check("shmdt", shmdt(q) == 0);
    check("shmdt_invalid", shmdt((char *)p + 1) == -1 && errno == EINVAL);
    check("shm_rmid", shmctl(shm, IPC_RMID, 0) == 0);
    p[2] = 5;
    check("shm_lives_after_rmid", p[2] == 5 && p[1] == 42);
    check("shm_stat_after_rmid", shmctl(shm, IPC_STAT, &ds) == 0 && (ds.shm_perm.mode & 01000));
    check("shm_key_free", shmget(0x1234, 100, 0) == -1 && errno == ENOENT);
    check("shmdt_final", shmdt(p) == 0);
    check("shm_gone", shmctl(shm, IPC_STAT, &ds) == -1 && errno == EINVAL);

    // ---- semaphores ----
    int sem = semget(0x2345, 2, IPC_CREAT | 0600);
    check("semget", sem >= 0);
    union semun u = {.val = 0};
    check("setval", semctl(sem, 0, SETVAL, u) == 0 && semctl(sem, 0, GETVAL) == 0);
    struct sembuf up = {0, 1, 0}, down = {0, -1, 0}, nowait = {0, -1, IPC_NOWAIT};
    check("nowait", semop(sem, &nowait, 1) == -1 && errno == EAGAIN);
    f = fork();
    if (f == 0) {
        usleep(150000);
        semop(sem, &up, 1);
        _exit(0);
    }
    check("blocks_and_wakes", semop(sem, &down, 1) == 0);
    waitpid(f, 0, 0);
    check("getncnt_zero", semctl(sem, 0, GETNCNT) == 0);
    // While waiting: the counter shows up.
    f = fork();
    if (f == 0) {
        semop(sem, &down, 1);
        _exit(0);
    }
    int seen = 0;
    for (int i = 0; i < 200 && !seen; i++) {
        usleep(5000);
        seen = semctl(sem, 0, GETNCNT) == 1;
    }
    check("getncnt", seen);
    semop(sem, &up, 1);
    waitpid(f, 0, 0);
    // All or nothing: the second semaphore is missing, nothing changes.
    struct sembuf pair[2] = {{0, 1, 0}, {1, -1, IPC_NOWAIT}};
    check("atomic", semop(sem, pair, 2) == -1 && errno == EAGAIN && semctl(sem, 0, GETVAL) == 0);
    struct sembuf outside = {5, 1, 0};
    check("outside_the_set", semop(sem, &outside, 1) == -1 && errno == EFBIG);
    struct sembuf overflow = {0, 32767, 0};
    semop(sem, &overflow, 1);
    check("erange", semop(sem, &up, 1) == -1 && errno == ERANGE);
    unsigned short all[2];
    check("getall", semctl(sem, 0, GETALL, all) == 0 && all[0] == 32767 && all[1] == 0);
    all[0] = 3;
    all[1] = 4;
    check("setall", semctl(sem, 0, SETALL, all) == 0 && semctl(sem, 1, GETVAL) == 4);
    // SEM_UNDO undoes on process exit.
    f = fork();
    if (f == 0) {
        struct sembuf d = {1, -3, SEM_UNDO};
        semop(sem, &d, 1);
        _exit(0);
    }
    waitpid(f, 0, 0);
    check("sem_undo", semctl(sem, 1, GETVAL) == 4);
    struct timespec t = {0, 50000000};
    struct sembuf zero = {0, 0, 0};
    check("timedop", semtimedop(sem, &zero, 1, &t) == -1 && errno == EAGAIN);
    // A waiter that loses the semaphore gets EIDRM.
    f = fork();
    if (f == 0) {
        struct sembuf z = {1, 0, 0};
        int r = semop(sem, &z, 1);
        _exit(r == -1 && errno == EIDRM ? 0 : 1);
    }
    usleep(100000);
    check("sem_rmid", semctl(sem, 0, IPC_RMID) == 0);
    int st = 0;
    waitpid(f, &st, 0);
    check("eidrm", WIFEXITED(st) && WEXITSTATUS(st) == 0);
    check("sem_gone", semctl(sem, 0, GETVAL) == -1 && errno == EINVAL);

    // ---- message queues ----
    int q1 = msgget(0x3456, IPC_CREAT | 0600);
    check("msgget", q1 >= 0);
    struct message m = {1, "first"}, r;
    check("msgsnd", msgsnd(q1, &m, 6, 0) == 0);
    m.type = 5;
    strcpy(m.text, "five");
    msgsnd(q1, &m, 5, 0);
    m.type = 3;
    strcpy(m.text, "three");
    msgsnd(q1, &m, 6, 0);
    struct msqid_ds qs;
    check("msg_stat", msgctl(q1, IPC_STAT, &qs) == 0 && qs.msg_qnum == 3 && qs.msg_cbytes == 17);
    check("rcv_type", msgrcv(q1, &r, 64, 5, 0) == 5 && !strcmp(r.text, "five"));
    check("rcv_lowest", msgrcv(q1, &r, 64, -4, 0) == 6 && r.type == 1);
    check("rcv_except", msgrcv(q1, &r, 64, 7, MSG_EXCEPT) == 6 && r.type == 3);
    check("rcv_empty", msgrcv(q1, &r, 64, 0, IPC_NOWAIT) == -1 && errno == ENOMSG);
    m.type = 2;
    strcpy(m.text, "lengthy");
    msgsnd(q1, &m, 8, 0);
    check("e2big", msgrcv(q1, &r, 3, 0, 0) == -1 && errno == E2BIG);
    check("noerror", msgrcv(q1, &r, 3, 0, MSG_NOERROR) == 3 && !strncmp(r.text, "len", 3));
    check("type_zero", (m.type = 0, msgsnd(q1, &m, 1, 0)) == -1 && errno == EINVAL);
    // Blocks until the child sends; the child blocks until there is room.
    f = fork();
    if (f == 0) {
        struct message x = {9, "from child"};
        usleep(150000);
        msgsnd(q1, &x, 11, 0);
        _exit(0);
    }
    check("rcv_blocks", msgrcv(q1, &r, 64, 9, 0) == 11 && !strcmp(r.text, "from child"));
    waitpid(f, 0, 0);
    // Full queue: IPC_NOWAIT gives EAGAIN, and emptying frees it.
    qs.msg_qbytes = 64;
    check("msg_set", msgctl(q1, IPC_SET, &qs) == 0);
    struct message big = {1};
    memset(big.text, 'x', 64);
    check("full_first", msgsnd(q1, &big, 64, 0) == 0);
    check("full_nowait", msgsnd(q1, &big, 1, IPC_NOWAIT) == -1 && errno == EAGAIN);
    f = fork();
    if (f == 0) {
        usleep(150000);
        struct message d;
        msgrcv(q1, &d, 64, 0, 0);
        _exit(0);
    }
    check("snd_blocks", msgsnd(q1, &big, 1, 0) == 0);
    waitpid(f, 0, 0);
    // RMID wakes whoever is waiting.
    msgrcv(q1, &r, 64, 0, 0);
    f = fork();
    if (f == 0) {
        struct message d;
        int rr = msgrcv(q1, &d, 64, 0, 0);
        _exit(rr == -1 && errno == EIDRM ? 0 : 1);
    }
    usleep(100000);
    check("msg_rmid", msgctl(q1, IPC_RMID, 0) == 0);
    waitpid(f, &st, 0);
    check("msg_eidrm", WIFEXITED(st) && WEXITSTATUS(st) == 0);
    check("msg_gone", msgsnd(q1, &m, 1, 0) == -1 && errno == EINVAL);
    printf("end %d\n", errors);
    return errors != 0;
}
