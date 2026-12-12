// Trava entre execuções separadas do loader. "segura": trava e espera o arquivo de saída aparecer.
// "tenta": a trava de fora tem de ser vista (o pid dela, de outro contêiner, aparece como 0).
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 5) return 2;
    int fd = open(argv[2], O_CREAT | O_RDWR, 0600);
    if (fd < 0) return 3;
    struct flock fl = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_len = 10};
    if (strcmp(argv[1], "segura") == 0) {
        if (fcntl(fd, F_SETLK, &fl) != 0) return 4;
        close(open(argv[3], O_CREAT | O_WRONLY, 0600));
        for (int i = 0; i < 3000 && access(argv[4], F_OK) != 0; i++) usleep(10000);
        puts("solto");
        return 0;
    }
    if (fcntl(fd, F_SETLK, &fl) != -1 || (errno != EAGAIN && errno != EACCES)) return 5;
    if (fcntl(fd, F_GETLK, &fl) != 0 || fl.l_type != F_WRLCK || fl.l_pid < 0) return 6;
    // Libera quem segura e espera a vez.
    close(open(argv[4], O_CREAT | O_WRONLY, 0600));
    fl = (struct flock){.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_len = 10};
    if (fcntl(fd, F_SETLKW, &fl) != 0) return 7;
    puts("tomado");
    return 0;
}
