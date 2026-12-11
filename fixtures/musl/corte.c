// Corte de um arquivo do disco que outra execução do loader tem mapeado. "mapeia": mapeia e lê sem
// parar até o arquivo de saída aparecer. "corta": encolhe, estende e escreve.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 5) return 2;
    int fd = open(argv[2], O_CREAT | O_RDWR, 0600);
    if (fd < 0) return 3;
    if (strcmp(argv[1], "mapeia") == 0) {
        if (ftruncate(fd, 1 << 20) != 0) return 4;
        volatile char *m = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (m == MAP_FAILED) return 5;
        m[0] = 'a';
        close(open(argv[3], O_CREAT | O_WRONLY, 0600));
        // Lê o começo (que nunca é cortado) durante o corte, e escreve nele também.
        time_t t0 = time(0);
        for (long i = 0; access(argv[4], F_OK) != 0; i++) {
            if (m[0] != 'a') return 6;
            m[1] = (char)i;
            if (i % 1024 == 0 && time(0) - t0 > 60) return 7;
        }
        if (m[800000] != 'Z') return 8;
        puts("visto");
        return 0;
    }
    for (int i = 0; i < 50; i++) {
        if (ftruncate(fd, 4096) != 0) return 9;
        if (ftruncate(fd, 1 << 20) != 0) return 10;
    }
    if (pwrite(fd, "Z", 1, 800000) != 1) return 11;
    close(open(argv[4], O_CREAT | O_WRONLY, 0600));
    puts("cortado");
    return 0;
}
