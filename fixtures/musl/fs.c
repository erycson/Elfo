#include <stdio.h>
#include <pthread.h>

/* Lê o self pointer via %fs:0 (exercita a emulação de acesso fs:). */
int main(void) {
    void *via_fs;
    __asm__ volatile("movq %%fs:0, %0" : "=r"(via_fs));
    printf("fs0 %s\n", via_fs == (void *)pthread_self() && via_fs != 0 ? "ok" : "bad");
    return 0;
}
