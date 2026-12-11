// Permissões virtuais: "criar" define modos e donos; "ler" mostra o que persistiu; "fork" confere
// que um filho enxerga (e define) permissões da árvore.
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static void mostra(const char *p) {
    struct stat s;
    if (lstat(p, &s) < 0) { printf("%s=erro\n", p); return; }
    printf("%s=%o %u %u\n", p, s.st_mode & 07777, s.st_uid, s.st_gid);
}

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    umask(022);
    if (!strcmp(argv[1], "criar")) {
        int fd = open("/privado", O_CREAT | O_WRONLY, 0600);
        close(fd);
        fd = open("/comum", O_CREAT | O_WRONLY, 0644);
        close(fd);
        fd = open("/exec", O_CREAT | O_WRONLY, 0755);
        close(fd);
        mkdir("/dir700", 0700);
        mkdir("/dir755", 0755);
        mkfifo("/fifo", 0640);
        fd = open("/dono", O_CREAT | O_WRONLY, 0644);
        close(fd);
        chown("/dono", 1000, 100);
        chmod("/exec", 04711);
        rename("/privado", "/renomeado");
        link("/comum", "/hard");
        chmod("/hard", 0444);
    } else if (!strcmp(argv[1], "ler")) {
        const char *l[] = {"/renomeado", "/comum", "/hard", "/exec", "/dir700", "/dir755", "/fifo", "/dono"};
        for (unsigned i = 0; i < sizeof l / sizeof *l; i++) mostra(l[i]);
    } else if (!strcmp(argv[1], "fork")) {
        int fd = open("/f", O_CREAT | O_WRONLY, 0640);
        close(fd);
        pid_t p = fork();
        if (p == 0) { chmod("/f", 0600); chown("/f", 5, 6); _exit(0); }
        int st;
        waitpid(p, &st, 0);
        mostra("/f");
    }
    return 0;
}
