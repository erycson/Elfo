// smallmaps KB MB: maps memory in pieces of KB KiB, each touched, until it has MB MiB or is refused.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>

int main(int argc, char **argv) {
    if (argc < 3) return 2;
    size_t piece = (size_t)atol(argv[1]) << 10, most = (size_t)atol(argv[2]) << 20;
    for (size_t had = 0; had < most; had += piece) {
        char *p = mmap(0, piece, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED) {
            printf("refused at %zu MiB\n", had >> 20);
            return 3;
        }
        memset(p, 1, piece);
    }
    puts("all");
    return 0;
}
