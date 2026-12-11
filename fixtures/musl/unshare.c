// unshare: UTS e IPC viram do processo; PID e rede ficam proibidos.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/msg.h>
#include <sys/utsname.h>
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

static void le_host(char *dst, int n) {
    int fd = open("/proc/sys/kernel/hostname", O_RDONLY);
    int r = read(fd, dst, n - 1);
    close(fd);
    dst[r > 0 ? r : 0] = 0;
    if (r > 0 && dst[r - 1] == '\n') dst[r - 1] = 0;
}

int main(void) {
    struct utsname u;
    char h[80];
    confere("uname", uname(&u) == 0 && !strcmp(u.sysname, "Linux"));
    confere("sethostname", sethostname("compartilhado", 13) == 0);
    uname(&u);
    le_host(h, sizeof h);
    confere("hostname_uname_proc", !strcmp(u.nodename, "compartilhado") && !strcmp(h, "compartilhado"));
    confere("host_longo", sethostname("x", 100) == -1 && errno == EINVAL);
    confere("domain", setdomainname("dom", 3) == 0 && (uname(&u), !strcmp(u.domainname, "dom")));

    // Sem unshare, o filho enxerga o nome que o pai mudou depois.
    int p[2];
    pipe(p);
    pid_t f = fork();
    if (f == 0) {
        char b;
        read(p[0], &b, 1);
        struct utsname v;
        uname(&v);
        _exit(!strcmp(v.nodename, "novo") ? 0 : 1);
    }
    sethostname("novo", 4);
    write(p[1], "x", 1);
    int st;
    waitpid(f, &st, 0);
    confere("host_global", WIFEXITED(st) && WEXITSTATUS(st) == 0);

    // Com CLONE_NEWUTS, o filho muda só o dele.
    f = fork();
    if (f == 0) {
        if (unshare(CLONE_NEWUTS) != 0) _exit(2);
        sethostname("isolado", 7);
        struct utsname v;
        uname(&v);
        _exit(!strcmp(v.nodename, "isolado") ? 0 : 1);
    }
    waitpid(f, &st, 0);
    confere("uts_isolado", WIFEXITED(st) && WEXITSTATUS(st) == 0);
    uname(&u);
    confere("uts_pai_igual", !strcmp(u.nodename, "novo"));

    // IPC: a fila do pai some dentro do espaço novo, e o que o filho cria não vaza.
    int q = msgget(0x7777, IPC_CREAT | 0600);
    confere("msgget", q >= 0);
    f = fork();
    if (f == 0) {
        if (unshare(CLONE_NEWIPC) != 0) _exit(2);
        if (msgget(0x7777, 0) != -1 || errno != ENOENT) _exit(3);
        int mine = msgget(0x7777, IPC_CREAT | IPC_EXCL | 0600);
        if (mine < 0) _exit(4);
        msgctl(mine, IPC_RMID, 0);
        msgctl(q, IPC_RMID, 0);
        _exit(errno == EINVAL ? 0 : 5);
    }
    waitpid(f, &st, 0);
    confere("ipc_isolado", WIFEXITED(st) && WEXITSTATUS(st) == 0);
    confere("ipc_pai_intacto", msgctl(q, IPC_RMID, 0) == 0);

    confere("newpid", unshare(CLONE_NEWPID) == -1 && errno == EPERM);
    confere("newnet", unshare(CLONE_NEWNET) == -1 && errno == EPERM);
    confere("flag_invalida", unshare(0x1) == -1 && errno == EINVAL);
    confere("newns_ok", unshare(CLONE_NEWNS) == 0);
    printf("fim %d\n", erros);
    return erros != 0;
}
