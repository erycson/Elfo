// Links simbólicos no disco: nativos (relativos, existentes, dentro da raiz) e LX (o resto).
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include <sys/stat.h>

static void rl(const char *p) {
    char b[256];
    ssize_t n = readlink(p, b, sizeof b - 1);
    if (n < 0) { printf("%s=erro %d\n", p, errno); return; }
    b[n] = 0;
    struct stat st;
    lstat(p, &st);
    printf("%s=%s lnk=%d tam=%ld\n", p, b, S_ISLNK(st.st_mode) ? 1 : 0, (long)st.st_size);
}

static void le(const char *p) {
    char b[64] = {0};
    int fd = open(p, O_RDONLY);
    if (fd < 0) { printf("le %s=erro %d\n", p, errno); return; }
    ssize_t n = read(fd, b, sizeof b - 1);
    close(fd);
    printf("le %s=%.*s\n", p, (int)(n > 0 ? n : 0), b);
}

int main(void) {
    int fd = open("alvo.txt", O_WRONLY | O_CREAT, 0644);
    write(fd, "conteudo", 8);
    close(fd);
    mkdir("sub", 0755);
    fd = open("sub/dentro.txt", O_WRONLY | O_CREAT, 0644);
    write(fd, "dir", 3);
    close(fd);
    fd = open("a:b", O_WRONLY | O_CREAT, 0644);
    write(fd, "dois-pontos", 11);
    close(fd);

    printf("s1=%d\n", symlink("alvo.txt", "l1"));          // nativo (arquivo)
    printf("s2=%d\n", symlink("sub", "ld"));               // nativo (diretório)
    printf("s3=%d\n", symlink("../alvo.txt", "sub/up"));   // nativo, sobe um nível
    printf("s4=%d\n", symlink("nao-existe", "l2"));        // LX: alvo inexistente
    printf("s5=%d\n", symlink("/etc/passwd", "l3"));       // LX: absoluto
    printf("s6=%d\n", symlink("..", "esc"));               // LX: sai da raiz (o limite é a raiz do convidado)
    printf("s7=%d\n", symlink("a:b", "lc"));               // nativo, com caractere traduzido
    printf("s8=%d\n", symlink("./alvo.txt", "lp"));        // nativo, texto com "./"
    printf("s9=%d\n", symlink("sub//dentro.txt", "ldup")); // nativo, texto preservado com "//"
    const char *todos[] = {"l1", "ld", "sub/up", "l2", "l3", "esc", "lc", "lp", "ldup"};
    for (int i = 0; i < 9; i++) rl(todos[i]);
    le("l1");
    le("ld/dentro.txt");
    le("sub/up");
    le("lc");
    le("lp");
    le("ldup");
    printf("dup=%d errno=%d\n", symlink("alvo.txt", "l1"), errno);
    // unlink do link para diretório e do link para arquivo; o alvo continua.
    printf("u1=%d u2=%d\n", unlink("ld"), unlink("l1"));
    rl("l1");
    printf("rename=%d\n", rename("lp", "lp2"));
    rl("lp2");
    le("lp2");
    le("alvo.txt");
    return 0;
}
