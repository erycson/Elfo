// The first process of a container ends while a child and a grandchild of another session still
// run: Linux kills them, so they never get to write.
#include <stdlib.h>
#include <unistd.h>

int main(void) {
    int ready[2];
    char c = 0;
    if (pipe(ready) != 0) return 1;
    if (fork() == 0) {
        setsid();
        if (fork() == 0) {
            write(ready[1], &c, 1);
            sleep(3);
            write(1, "grandchild ran on\n", 18);
            _exit(0);
        }
        write(ready[1], &c, 1);
        // Busy, not waiting.
        for (volatile long i = 0; i < 3000000000L; i++) {
        }
        write(1, "child ran on\n", 13);
        _exit(0);
    }
    if (read(ready[0], &c, 1) != 1 || read(ready[0], &c, 1) != 1) return 1;
    write(1, "first process ends\n", 19);
    return 3;
}
