// deepstack MB STEP DEPTH: with MB MiB of its own touched, a thread goes DEPTH KiB down its stack of
// 8 MiB, in frames of STEP KiB that are written from the bottom.
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static long step;

__attribute__((noinline)) static long down(long left) {
    volatile char frame[step << 10];
    frame[0] = 1;
    long below = left > step ? down(left - step) : 0;
    return below + frame[0];
}

static void *goes(void *depth) { return (void *)down((long)depth); }

int main(int argc, char **argv) {
    if (argc < 4) return 2;
    size_t held = (size_t)atol(argv[1]) << 20;
    char *p = malloc(held + 1);
    if (!p) return 3;
    memset(p, 1, held);
    __asm__ volatile("" : : "r"(p) : "memory");
    step = atol(argv[2]);
    pthread_attr_t a;
    pthread_t t;
    void *frames;
    pthread_attr_init(&a);
    pthread_attr_setstacksize(&a, 8 << 20);
    if (pthread_create(&t, &a, goes, (void *)atol(argv[3]))) return 4;
    pthread_join(t, &frames);
    printf("frames=%ld\n", (long)frames);
    return 0;
}
