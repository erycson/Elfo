#include <stdio.h>
#include <pthread.h>

static __thread long cells[8] = {10, 11, 12, 13, 14, 15, 16, 17};

/* The forms of fs: access with a register in the address, short ones included. */
static int forms(void) {
    long self, at, sum = 0, got;
    unsigned int low;
    __asm__ volatile("movq %%fs:0, %0" : "=r"(self));
    at = (long)cells - self;
    for (long i = 0; i < 1000; i++) {
        long k = i % 8, off = at + 8 * k;
        /* 4 bytes, then a test: the stub takes it along and keeps the flags. */
        __asm__ volatile("movq %%fs:(%1), %0; testq %0, %0" : "=&r"(got) : "b"(off) : "cc");
        sum += got;
        /* 3 bytes, then an add on the value just read. */
        __asm__ volatile("movl %%fs:(%1), %k0; addl $1, %k0" : "=&a"(low) : "b"(off) : "cc");
        sum += low;
        /* base + index * scale + displacement */
        __asm__ volatile("movq %%fs:8(%1,%2,8), %0" : "=r"(got) : "r"(at), "r"(k < 7 ? k : 6));
        sum += got;
        /* compare in memory: the flags must survive the stub. */
        unsigned char equal;
        __asm__ volatile("cmpq $12, %%fs:(%1); sete %0" : "=q"(equal) : "d"(off) : "cc");
        sum += 100 * equal;
        /* write, then read it back through C. */
        __asm__ volatile("movq %1, %%fs:(%0); nop; nop" ::"r"(off), "r"(cells[k] + 8) : "memory");
        sum += cells[k];
        cells[k] -= 8;
    }
    return sum == 76375;
}

static void *thread(void *ok) {
    *(int *)ok = forms();
    return 0;
}

/* Reads the self pointer through %fs:0 (exercises the emulation of fs: accesses). */
int main(void) {
    void *via_fs;
    __asm__ volatile("movq %%fs:0, %0" : "=r"(via_fs));
    printf("fs0 %s\n", via_fs == (void *)pthread_self() && via_fs != 0 ? "ok" : "bad");
    pthread_t t;
    int other = 0, mine;
    pthread_create(&t, 0, thread, &other);
    mine = forms();
    pthread_join(t, 0);
    printf("forms %s\n", mine && other ? "ok" : "bad");
    return 0;
}
