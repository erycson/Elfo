#include <stdio.h>
#include <pthread.h>

/* Reads the self pointer through %fs:0 (exercises the emulation of fs: accesses). */
int main(void) {
    void *via_fs;
    __asm__ volatile("movq %%fs:0, %0" : "=r"(via_fs));
    printf("fs0 %s\n", via_fs == (void *)pthread_self() && via_fs != 0 ? "ok" : "bad");
    return 0;
}
