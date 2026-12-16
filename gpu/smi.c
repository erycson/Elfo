// The `nvidia-smi` of a container given the graphics card: Elfo runs the one of Windows and
// leaves out the processes of Windows. A file asked for with `-f` is one of the container's.
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

#define ELFO_GPU 0x454c4601L
enum { START = 8, READ = 9, EXIT = 10 };

int main(int argc, char **argv) {
    char *args[256];
    int n = 0;
    FILE *out = stdout;
    for (int i = 1; i < argc && n < 256; i++) {
        const char *file = 0;
        if ((!strcmp(argv[i], "-f") || !strcmp(argv[i], "--filename")) && i + 1 < argc)
            file = argv[++i];
        else if (!strncmp(argv[i], "--filename=", 11))
            file = argv[i] + 11;
        else
            args[n++] = argv[i];
        if (file && !(out = fopen(file, "w"))) {
            perror(file);
            return 1;
        }
    }
    syscall(ELFO_GPU, START, args, (long)n);
    char buffer[4096];
    long got;
    while ((got = syscall(ELFO_GPU, READ, buffer, sizeof buffer)) > 0) {
        fwrite(buffer, 1, (size_t)got, out);
        // A loop shows each sample as it comes.
        fflush(out);
    }
    long code = syscall(ELFO_GPU, EXIT, 0, 0);
    if (code == 4) puts("Unable to change or write that from a container: Insufficient Permissions");
    if (code == 9) puts("NVIDIA-SMI has failed because it could not be run on the host.");
    return (int)code;
}
