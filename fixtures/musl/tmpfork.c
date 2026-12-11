// Temp FS entre processos do fork: o que um faz o outro vê, com os dois vivos e depois que um sai.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CONFERE(c)                                                              \
    do {                                                                        \
        if (!(c)) {                                                             \
            printf("FALHOU linha %d (errno %d)\n", __LINE__, errno);            \
            fflush(stdout);                                                     \
            _exit(1);                                                           \
        }                                                                       \
    } while (0)

static int ida[2], volta[2];

static void avisa(int *p) { char c = 'x'; CONFERE(write(p[1], &c, 1) == 1); }
static void espera(int *p) { char c; CONFERE(read(p[0], &c, 1) == 1); }

static char *caminho(const char *dir, const char *nome) {
    static char buf[4][512];
    static int i;
    char *b = buf[i = (i + 1) % 4];
    snprintf(b, 512, "%s/%s", dir, nome);
    return b;
}

static void escreve(const char *p, const char *texto) {
    int fd = open(p, O_CREAT | O_WRONLY | O_TRUNC, 0640);
    CONFERE(fd >= 0);
    CONFERE(write(fd, texto, strlen(texto)) == (ssize_t)strlen(texto));
    close(fd);
}

static void confere_texto(const char *p, const char *texto) {
    char buf[256] = {0};
    int fd = open(p, O_RDONLY);
    CONFERE(fd >= 0);
    CONFERE(read(fd, buf, sizeof buf - 1) == (ssize_t)strlen(texto));
    CONFERE(strcmp(buf, texto) == 0);
    close(fd);
}

int main(int argc, char **argv) {
    CONFERE(argc == 2);
    const char *d = argv[1];
    CONFERE(mkdir(caminho(d, "tf"), 0755) == 0);
    d = strdup(caminho(d, "tf"));

    escreve(caminho(d, "antes"), "do pai");
    int cursor = open(caminho(d, "cursor"), O_CREAT | O_RDWR, 0600);
    CONFERE(cursor >= 0 && write(cursor, "ab", 2) == 2);
    // Mapeado antes do fork; o resto do mapeamento fica além do fim.
    int mapa = open(caminho(d, "mapa"), O_CREAT | O_RDWR, 0600);
    CONFERE(mapa >= 0 && ftruncate(mapa, 1 << 20) == 0);
    char *m = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, mapa, 0);
    CONFERE(m != MAP_FAILED);
    char *anon = mmap(0, 8 << 20, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    CONFERE(anon != MAP_FAILED);
    anon[10] = 'p';
    CONFERE(pipe(ida) == 0 && pipe(volta) == 0);

    pid_t f = fork();
    CONFERE(f >= 0);
    if (f == 0) {
        confere_texto(caminho(d, "antes"), "do pai");
        CONFERE(anon[10] == 'p');
        anon[7 << 20] = 'f';
        // O cursor é da descrição: o que o filho escreve anda para o pai.
        CONFERE(write(cursor, "cd", 2) == 2);
        m[0] = 'F';
        m[900000] = 'G';
        escreve(caminho(d, "novo"), "do filho");
        CONFERE(rename(caminho(d, "antes"), caminho(d, "depois")) == 0);
        CONFERE(mkdir(caminho(d, "sub"), 0700) == 0);
        CONFERE(symlink("novo", caminho(d, "atalho")) == 0);
        CONFERE(chmod(caminho(d, "novo"), 0600) == 0);
        // Passa de um segmento.
        int g = open(caminho(d, "grande"), O_CREAT | O_WRONLY, 0600);
        CONFERE(g >= 0);
        static char bloco[1 << 16];
        for (int i = 0; i < 80; i++) {
            memset(bloco, i + 1, sizeof bloco);
            CONFERE(write(g, bloco, sizeof bloco) == sizeof bloco);
        }
        close(g);
        avisa(volta);
        espera(ida);
        // O pai mexeu com o filho vivo.
        confere_texto(caminho(d, "resposta"), "do pai, depois");
        CONFERE(access(caminho(d, "novo"), F_OK) == -1 && errno == ENOENT);
        CONFERE(m[1] == 'P');
        // Neto: vê tudo e deixa algo para o avô.
        pid_t n = fork();
        CONFERE(n >= 0);
        if (n == 0) {
            confere_texto(caminho(d, "resposta"), "do pai, depois");
            CONFERE(anon[7 << 20] == 'f' && m[1] == 'P');
            escreve(caminho(d, "neto"), "do neto");
            anon[5 << 20] = 'n';
            _exit(0);
        }
        int s;
        CONFERE(waitpid(n, &s, 0) == n && WIFEXITED(s) && WEXITSTATUS(s) == 0);
        confere_texto(caminho(d, "neto"), "do neto");
        _exit(0);
    }

    espera(volta);
    confere_texto(caminho(d, "novo"), "do filho");
    confere_texto(caminho(d, "depois"), "do pai");
    CONFERE(access(caminho(d, "antes"), F_OK) == -1 && errno == ENOENT);
    CONFERE(anon[7 << 20] == 'f');
    CONFERE(m[0] == 'F' && m[900000] == 'G');
    CONFERE(lseek(cursor, 0, SEEK_CUR) == 4);
    char quatro[5] = {0};
    CONFERE(pread(cursor, quatro, 4, 0) == 4 && strcmp(quatro, "abcd") == 0);
    struct stat st;
    CONFERE(stat(caminho(d, "novo"), &st) == 0 && (st.st_mode & 0777) == 0600);
    CONFERE(stat(caminho(d, "sub"), &st) == 0 && S_ISDIR(st.st_mode));
    confere_texto(caminho(d, "atalho"), "do filho");
    escreve(caminho(d, "resposta"), "do pai, depois");
    CONFERE(unlink(caminho(d, "novo")) == 0);
    m[1] = 'P';
    avisa(ida);

    int s;
    CONFERE(waitpid(f, &s, 0) == f && WIFEXITED(s) && WEXITSTATUS(s) == 0);
    // O filho saiu: o que ele criou continua.
    confere_texto(caminho(d, "neto"), "do neto");
    CONFERE(anon[5 << 20] == 'n' && anon[7 << 20] == 'f');
    int g = open(caminho(d, "grande"), O_RDONLY);
    CONFERE(g >= 0 && fstat(g, &st) == 0 && st.st_size == 80 << 16);
    static char bloco[1 << 16];
    for (int i = 0; i < 80; i++) {
        CONFERE(read(g, bloco, sizeof bloco) == sizeof bloco);
        CONFERE(bloco[0] == i + 1 && bloco[sizeof bloco - 1] == i + 1);
    }
    close(g);

    // Encolher e esburacar em outro processo não pode descolar o mapeamento deste.
    f = fork();
    CONFERE(f >= 0);
    if (f == 0) {
        CONFERE(ftruncate(mapa, 4096) == 0);
        CONFERE(ftruncate(mapa, 1 << 20) == 0);
        CONFERE(pwrite(mapa, "Z", 1, 900000) == 1);
        _exit(0);
    }
    CONFERE(waitpid(f, &s, 0) == f && WEXITSTATUS(s) == 0);
    CONFERE(m[0] == 'F' && m[1] == 'P' && m[900000] == 'Z');

    // Mapeado além do fim; outro processo estende o arquivo e o mapeamento passa a mostrá-lo.
    int curto = open(caminho(d, "curto"), O_CREAT | O_RDWR, 0600);
    CONFERE(curto >= 0 && ftruncate(curto, 10) == 0);
    char *c = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, curto, 0);
    CONFERE(c != MAP_FAILED);
    f = fork();
    CONFERE(f >= 0);
    if (f == 0) {
        CONFERE(pwrite(curto, "longe", 5, 600000) == 5);
        _exit(0);
    }
    CONFERE(waitpid(f, &s, 0) == f && WEXITSTATUS(s) == 0);
    CONFERE(memcmp(c + 600000, "longe", 5) == 0);
    c[500000] = 'q';
    char q;
    CONFERE(pread(curto, &q, 1, 500000) == 1 && q == 'q');
    CONFERE(unlink(caminho(d, "curto")) == 0);

    DIR *dir = opendir(d);
    CONFERE(dir);
    int nomes = 0;
    struct dirent *e;
    while ((e = readdir(dir))) nomes += e->d_name[0] != '.';
    // cursor, mapa, depois, sub, atalho, grande, resposta, neto
    CONFERE(nomes == 8);
    closedir(dir);
    puts("tmpfork ok");
    return 0;
}
