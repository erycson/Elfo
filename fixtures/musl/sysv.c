// IPC SysV: memória compartilhada, semáforos e filas de mensagens, entre processos.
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

static int erros;
static void confere(const char *nome, int ok) {
    printf("%s %s", nome, ok ? "ok" : "FALHOU");
    if (!ok) printf(": %s", strerror(errno));
    printf("\n");
    fflush(stdout);
    erros += !ok;
}

union semun { int val; struct semid_ds *buf; unsigned short *array; };
struct mensagem { long tipo; char texto[64]; };

int main(void) {
    // ---- memória compartilhada ----
    int shm = shmget(0x1234, 8192, IPC_CREAT | 0600);
    confere("shmget", shm >= 0);
    confere("shmget_igual", shmget(0x1234, 100, 0) == shm);
    confere("shmget_excl", shmget(0x1234, 100, IPC_CREAT | IPC_EXCL) == -1 && errno == EEXIST);
    confere("shmget_grande", shmget(0x1234, 1 << 20, 0) == -1 && errno == EINVAL);
    confere("shmget_ausente", shmget(0x9999, 100, 0) == -1 && errno == ENOENT);
    int *p = shmat(shm, 0, 0);
    confere("shmat", p != (void *)-1);
    struct shmid_ds ds;
    confere("shm_stat", shmctl(shm, IPC_STAT, &ds) == 0 && ds.shm_segsz == 8192 && ds.shm_nattch == 1);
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
    confere("shm_filho", p[1] == 42);
    // Outro attach do mesmo segmento enxerga os mesmos dados.
    int *q = shmat(shm, 0, SHM_RDONLY);
    confere("shm_rdonly", q != (void *)-1 && q[1] == 42);
    confere("shmdt", shmdt(q) == 0);
    confere("shmdt_invalido", shmdt((char *)p + 1) == -1 && errno == EINVAL);
    confere("shm_rmid", shmctl(shm, IPC_RMID, 0) == 0);
    p[2] = 5;
    confere("shm_vive_apos_rmid", p[2] == 5 && p[1] == 42);
    confere("shm_stat_apos_rmid", shmctl(shm, IPC_STAT, &ds) == 0 && (ds.shm_perm.mode & 01000));
    confere("shm_chave_livre", shmget(0x1234, 100, 0) == -1 && errno == ENOENT);
    confere("shmdt_final", shmdt(p) == 0);
    confere("shm_some", shmctl(shm, IPC_STAT, &ds) == -1 && errno == EINVAL);

    // ---- semáforos ----
    int sem = semget(0x2345, 2, IPC_CREAT | 0600);
    confere("semget", sem >= 0);
    union semun u = {.val = 0};
    confere("setval", semctl(sem, 0, SETVAL, u) == 0 && semctl(sem, 0, GETVAL) == 0);
    struct sembuf sobe = {0, 1, 0}, desce = {0, -1, 0}, nowait = {0, -1, IPC_NOWAIT};
    confere("nowait", semop(sem, &nowait, 1) == -1 && errno == EAGAIN);
    f = fork();
    if (f == 0) {
        usleep(150000);
        semop(sem, &sobe, 1);
        _exit(0);
    }
    confere("bloqueia_e_acorda", semop(sem, &desce, 1) == 0);
    waitpid(f, 0, 0);
    confere("getncnt_zero", semctl(sem, 0, GETNCNT) == 0);
    // Esperando: o contador aparece.
    f = fork();
    if (f == 0) {
        semop(sem, &desce, 1);
        _exit(0);
    }
    int visto = 0;
    for (int i = 0; i < 200 && !visto; i++) {
        usleep(5000);
        visto = semctl(sem, 0, GETNCNT) == 1;
    }
    confere("getncnt", visto);
    semop(sem, &sobe, 1);
    waitpid(f, 0, 0);
    // Tudo ou nada: o segundo semáforo falta, nada muda.
    struct sembuf par[2] = {{0, 1, 0}, {1, -1, IPC_NOWAIT}};
    confere("atomico", semop(sem, par, 2) == -1 && errno == EAGAIN && semctl(sem, 0, GETVAL) == 0);
    struct sembuf fora = {5, 1, 0};
    confere("fora_do_conjunto", semop(sem, &fora, 1) == -1 && errno == EFBIG);
    struct sembuf estoura = {0, 32767, 0};
    semop(sem, &estoura, 1);
    confere("erange", semop(sem, &sobe, 1) == -1 && errno == ERANGE);
    unsigned short todos[2];
    confere("getall", semctl(sem, 0, GETALL, todos) == 0 && todos[0] == 32767 && todos[1] == 0);
    todos[0] = 3;
    todos[1] = 4;
    confere("setall", semctl(sem, 0, SETALL, todos) == 0 && semctl(sem, 1, GETVAL) == 4);
    // SEM_UNDO desfaz na saída do processo.
    f = fork();
    if (f == 0) {
        struct sembuf d = {1, -3, SEM_UNDO};
        semop(sem, &d, 1);
        _exit(0);
    }
    waitpid(f, 0, 0);
    confere("sem_undo", semctl(sem, 1, GETVAL) == 4);
    struct timespec t = {0, 50000000};
    struct sembuf zero = {0, 0, 0};
    confere("timedop", semtimedop(sem, &zero, 1, &t) == -1 && errno == EAGAIN);
    // Quem espera e perde o semáforo recebe EIDRM.
    f = fork();
    if (f == 0) {
        struct sembuf z = {1, 0, 0};
        int r = semop(sem, &z, 1);
        _exit(r == -1 && errno == EIDRM ? 0 : 1);
    }
    usleep(100000);
    confere("sem_rmid", semctl(sem, 0, IPC_RMID) == 0);
    int st = 0;
    waitpid(f, &st, 0);
    confere("eidrm", WIFEXITED(st) && WEXITSTATUS(st) == 0);
    confere("sem_some", semctl(sem, 0, GETVAL) == -1 && errno == EINVAL);

    // ---- filas de mensagens ----
    int q1 = msgget(0x3456, IPC_CREAT | 0600);
    confere("msgget", q1 >= 0);
    struct mensagem m = {1, "primeira"}, r;
    confere("msgsnd", msgsnd(q1, &m, 9, 0) == 0);
    m.tipo = 5;
    strcpy(m.texto, "cinco");
    msgsnd(q1, &m, 6, 0);
    m.tipo = 3;
    strcpy(m.texto, "tres");
    msgsnd(q1, &m, 5, 0);
    struct msqid_ds qs;
    confere("msg_stat", msgctl(q1, IPC_STAT, &qs) == 0 && qs.msg_qnum == 3 && qs.msg_cbytes == 20);
    confere("rcv_tipo", msgrcv(q1, &r, 64, 5, 0) == 6 && !strcmp(r.texto, "cinco"));
    confere("rcv_menor", msgrcv(q1, &r, 64, -4, 0) == 9 && r.tipo == 1);
    confere("rcv_except", msgrcv(q1, &r, 64, 7, MSG_EXCEPT) == 5 && r.tipo == 3);
    confere("rcv_vazia", msgrcv(q1, &r, 64, 0, IPC_NOWAIT) == -1 && errno == ENOMSG);
    m.tipo = 2;
    strcpy(m.texto, "comprida");
    msgsnd(q1, &m, 9, 0);
    confere("e2big", msgrcv(q1, &r, 3, 0, 0) == -1 && errno == E2BIG);
    confere("noerror", msgrcv(q1, &r, 3, 0, MSG_NOERROR) == 3 && !strncmp(r.texto, "com", 3));
    confere("tipo_zero", (m.tipo = 0, msgsnd(q1, &m, 1, 0)) == -1 && errno == EINVAL);
    // Bloqueia até o filho mandar; o filho bloqueia até haver lugar.
    f = fork();
    if (f == 0) {
        struct mensagem x = {9, "do filho"};
        usleep(150000);
        msgsnd(q1, &x, 9, 0);
        _exit(0);
    }
    confere("rcv_bloqueia", msgrcv(q1, &r, 64, 9, 0) == 9 && !strcmp(r.texto, "do filho"));
    waitpid(f, 0, 0);
    // Fila cheia: IPC_NOWAIT dá EAGAIN, e esvaziar libera.
    qs.msg_qbytes = 64;
    confere("msg_set", msgctl(q1, IPC_SET, &qs) == 0);
    struct mensagem grande = {1};
    memset(grande.texto, 'x', 64);
    confere("cheia_primeira", msgsnd(q1, &grande, 64, 0) == 0);
    confere("cheia_nowait", msgsnd(q1, &grande, 1, IPC_NOWAIT) == -1 && errno == EAGAIN);
    f = fork();
    if (f == 0) {
        usleep(150000);
        struct mensagem d;
        msgrcv(q1, &d, 64, 0, 0);
        _exit(0);
    }
    confere("snd_bloqueia", msgsnd(q1, &grande, 1, 0) == 0);
    waitpid(f, 0, 0);
    // RMID acorda quem espera.
    msgrcv(q1, &r, 64, 0, 0);
    f = fork();
    if (f == 0) {
        struct mensagem d;
        int rr = msgrcv(q1, &d, 64, 0, 0);
        _exit(rr == -1 && errno == EIDRM ? 0 : 1);
    }
    usleep(100000);
    confere("msg_rmid", msgctl(q1, IPC_RMID, 0) == 0);
    waitpid(f, &st, 0);
    confere("msg_eidrm", WIFEXITED(st) && WEXITSTATUS(st) == 0);
    confere("msg_some", msgsnd(q1, &m, 1, 0) == -1 && errno == EINVAL);
    printf("fim %d\n", erros);
    return erros != 0;
}
