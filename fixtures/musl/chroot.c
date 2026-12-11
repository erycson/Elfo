// chroot: a raiz muda, ".." e links absolutos não saem da jaula, getcwd mostra o caminho de dentro.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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

static void escreve(const char *caminho, const char *texto) {
    int fd = open(caminho, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    write(fd, texto, strlen(texto));
    close(fd);
}

static int le(const char *caminho, char *b, int n) {
    int fd = open(caminho, O_RDONLY);
    if (fd < 0) return -1;
    int r = read(fd, b, n - 1);
    close(fd);
    if (r >= 0) b[r] = 0;
    return r;
}

int main(int argc, char **argv) {
    char base[200], p[300], b[200];
    snprintf(base, sizeof base, "%s/jaula", argc > 1 ? argv[1] : "/tmp");
    snprintf(p, sizeof p, "%s", base);
    mkdir(base, 0755);
    snprintf(p, sizeof p, "%s/dentro", base);
    mkdir(p, 0755);
    snprintf(p, sizeof p, "%s/de_dentro.txt", base);
    escreve(p, "dentro");
    snprintf(p, sizeof p, "%s/dentro/a.txt", base);
    escreve(p, "aa");
    // Um arquivo fora da jaula, ao lado dela.
    snprintf(p, sizeof p, "%s/../fora.txt", base);
    escreve(p, "fora");
    // Link absoluto: dentro da jaula aponta para a raiz dela.
    snprintf(p, sizeof p, "%s/abs", base);
    symlink("/de_dentro.txt", p);

    confere("chroot", chroot(base) == 0);
    confere("raiz_le", le("/de_dentro.txt", b, sizeof b) == 6 && !strcmp(b, "dentro"));
    confere("sem_fora", le("/fora.txt", b, sizeof b) == -1 && errno == ENOENT);
    confere("ponto_ponto_clampa", le("/../fora.txt", b, sizeof b) == -1 && errno == ENOENT);
    confere("ponto_ponto_fundo", le("/dentro/../../de_dentro.txt", b, sizeof b) == 6);
    confere("link_absoluto", le("/abs", b, sizeof b) == 6 && !strcmp(b, "dentro"));
    char cwd[200];
    confere("cwd_raiz", chdir("/") == 0 && getcwd(cwd, sizeof cwd) && !strcmp(cwd, "/"));
    confere("chdir_dentro", chdir("/dentro") == 0 && getcwd(cwd, sizeof cwd) && !strcmp(cwd, "/dentro"));
    confere("relativo", le("a.txt", b, sizeof b) == 2 && le("../de_dentro.txt", b, sizeof b) == 6);
    confere("cwd_sobe_ate_raiz", chdir("../../..") == 0 && getcwd(cwd, sizeof cwd) && !strcmp(cwd, "/"));
    struct stat st;
    confere("stat_raiz", stat("/", &st) == 0 && S_ISDIR(st.st_mode));
    confere("readlink", readlink("/abs", b, sizeof b) == 14 && !memcmp(b, "/de_dentro.txt", 14));
    confere("criar_dentro", (escreve("/novo.txt", "n"), le("/novo.txt", b, sizeof b) == 1));
    // Um filho herda a jaula.
    pid_t f = fork();
    if (f == 0) _exit(le("/de_dentro.txt", b, sizeof b) == 6 && le("/fora.txt", b, sizeof b) == -1 ? 0 : 1);
    int ws = 0;
    waitpid(f, &ws, 0);
    confere("filho_herda", WIFEXITED(ws) && WEXITSTATUS(ws) == 0);
    confere("chroot_aninhado", chroot("/dentro") == 0 && le("/a.txt", b, sizeof b) == 2 && le("/de_dentro.txt", b, sizeof b) == -1);
    printf("fim %d\n", erros);
    return erros != 0;
}
