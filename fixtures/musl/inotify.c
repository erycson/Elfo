// inotify: eventos de diretório e de arquivo, cookie de rename, IGNORED, bloqueio e entre processos.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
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

struct ev { int wd; unsigned mask, cookie; char nome[64]; };
static struct ev evs[64];

static int le_eventos(int ino) {
    char buf[4096] __attribute__((aligned(8)));
    int n = read(ino, buf, sizeof buf), k = 0;
    if (n <= 0) return n;
    for (char *p = buf; p < buf + n && k < 64;) {
        struct inotify_event *e = (void *)p;
        evs[k].wd = e->wd;
        evs[k].mask = e->mask;
        evs[k].cookie = e->cookie;
        snprintf(evs[k].nome, sizeof evs[k].nome, "%s", e->len ? e->name : "");
        k++;
        p += sizeof *e + e->len;
    }
    return k;
}

static int tem(int k, unsigned mask, const char *nome) {
    for (int i = 0; i < k; i++)
        if (evs[i].mask == mask && !strcmp(evs[i].nome, nome)) return 1;
    return 0;
}

static void escreve(const char *caminho, const char *t) {
    int fd = open(caminho, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    write(fd, t, strlen(t));
    close(fd);
}

int main(int argc, char **argv) {
    char dir[200], f[256], g[256], d[256];
    snprintf(dir, sizeof dir, "%s/w", argc > 1 ? argv[1] : "/tmp");
    mkdir(dir, 0755);
    snprintf(f, sizeof f, "%s/f", dir);
    snprintf(g, sizeof g, "%s/g", dir);
    snprintf(d, sizeof d, "%s/d", dir);

    int ino = inotify_init1(IN_NONBLOCK);
    confere("init", ino >= 0);
    confere("vazio", read(ino, evs, 1000) == -1 && errno == EAGAIN);
    confere("add_invalido", inotify_add_watch(ino, dir, 0) == -1 && errno == EINVAL);
    confere("add_inexistente", inotify_add_watch(ino, "/nao/existe", IN_ALL_EVENTS) == -1 && errno == ENOENT);
    int wd = inotify_add_watch(ino, dir, IN_ALL_EVENTS);
    confere("add", wd > 0);
    confere("add_repetido", inotify_add_watch(ino, dir, IN_ALL_EVENTS) == wd);

    escreve(f, "um");
    int k = le_eventos(ino);
    confere("criar", tem(k, IN_CREATE, "f") && tem(k, IN_OPEN, "f") && tem(k, IN_MODIFY, "f") &&
                         tem(k, IN_CLOSE_WRITE, "f"));
    // Repetidos seguidos se juntam.
    int fd = open(f, O_WRONLY);
    le_eventos(ino);
    write(fd, "a", 1);
    write(fd, "b", 1);
    close(fd);
    k = le_eventos(ino);
    int mods = 0;
    for (int i = 0; i < k; i++) mods += evs[i].mask == IN_MODIFY;
    confere("junta_repetidos", mods == 1 && tem(k, IN_CLOSE_WRITE, "f"));

    fd = open(f, O_RDONLY);
    char b[8];
    read(fd, b, sizeof b);
    close(fd);
    k = le_eventos(ino);
    confere("le", tem(k, IN_OPEN, "f") && tem(k, IN_ACCESS, "f") && tem(k, IN_CLOSE_NOWRITE, "f"));

    confere("chmod", chmod(f, 0600) == 0);
    k = le_eventos(ino);
    confere("attrib", tem(k, IN_ATTRIB, "f"));

    confere("rename", rename(f, g) == 0);
    k = le_eventos(ino);
    unsigned c1 = 0, c2 = 1;
    for (int i = 0; i < k; i++) {
        if (evs[i].mask == IN_MOVED_FROM && !strcmp(evs[i].nome, "f")) c1 = evs[i].cookie;
        if (evs[i].mask == IN_MOVED_TO && !strcmp(evs[i].nome, "g")) c2 = evs[i].cookie;
    }
    confere("moved", k == 2 && c1 != 0 && c1 == c2);

    confere("mkdir", mkdir(d, 0755) == 0);
    k = le_eventos(ino);
    confere("mkdir_evento", tem(k, IN_CREATE | IN_ISDIR, "d"));
    confere("rmdir", rmdir(d) == 0);
    k = le_eventos(ino);
    confere("rmdir_evento", tem(k, IN_DELETE | IN_ISDIR, "d"));

    // Vigia de arquivo: o evento vem sem nome, e quem escreve é outro processo.
    int wf = inotify_add_watch(ino, g, IN_MODIFY | IN_DELETE_SELF | IN_ATTRIB);
    confere("add_arquivo", wf > 0 && wf != wd);
    pid_t p = fork();
    if (p == 0) {
        usleep(150000);
        escreve(g, "do filho");
        _exit(0);
    }
    // Bloqueante: um poll espera o filho.
    struct pollfd pf = {ino, POLLIN, 0};
    confere("poll_espera", poll(&pf, 1, 5000) == 1 && (pf.revents & POLLIN));
    int n = -1;
    confere("fionread", ioctl(ino, FIONREAD, &n) == 0 && n > 0);
    k = le_eventos(ino);
    int proprio = 0;
    for (int i = 0; i < k; i++) proprio += evs[i].wd == wf && evs[i].mask == IN_MODIFY && !evs[i].nome[0];
    confere("evento_do_arquivo", proprio == 1);
    waitpid(p, 0, 0);

    // Buffer pequeno demais para o evento.
    unlink(g);
    char pouco[8];
    confere("buffer_pequeno", read(ino, pouco, sizeof pouco) == -1 && errno == EINVAL);
    k = le_eventos(ino);
    int delete_self = 0, ignorado = 0;
    for (int i = 0; i < k; i++) {
        delete_self += evs[i].wd == wf && evs[i].mask == IN_DELETE_SELF;
        ignorado += evs[i].wd == wf && evs[i].mask == IN_IGNORED;
    }
    confere("delete_self_ignored", delete_self == 1 && ignorado == 1 && tem(k, IN_DELETE, "g"));
    confere("rm_watch", inotify_rm_watch(ino, wd) == 0);
    k = le_eventos(ino);
    confere("rm_ignored", k == 1 && evs[0].mask == IN_IGNORED && evs[0].wd == wd);
    confere("rm_de_novo", inotify_rm_watch(ino, wd) == -1 && errno == EINVAL);

    // IN_ONESHOT.
    int w1 = inotify_add_watch(ino, dir, IN_CREATE | IN_ONESHOT);
    escreve(f, "x");
    escreve(g, "y");
    k = le_eventos(ino);
    confere("oneshot", w1 > 0 && k == 2 && evs[0].mask == IN_CREATE && evs[1].mask == IN_IGNORED);
    unlink(f);
    unlink(g);
    rmdir(dir);
    close(ino);
    printf("fim %d\n", erros);
    return erros != 0;
}
