// What an old call left on the stack changes nothing: neither a system call nor a fault that is
// put right can go wrong for it.
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

static volatile int caught;

static void on(int s) {
    (void)s;
    caught++;
}

__attribute__((noinline)) static void dirty(int byte) {
    char old[32768];
    memset(old, byte, sizeof old);
    __asm__ volatile("" : : "r"(old) : "memory");
}

int main(void) {
    signal(SIGTRAP, on);
    for (int byte = 0; byte < 256; byte++) {
        dirty(byte);
        if (getppid() < 0) return 1;
        // A page touched for the first time.
        char *page = mmap(0, 65536, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (page == MAP_FAILED) return 2;
        dirty(byte);
        page[40000] = 1;
        dirty(byte);
        __asm__ volatile("int3");
        munmap(page, 65536);
    }
    printf("dirtystack %s\n", caught == 256 ? "ok" : "FAILED");
    return 0;
}
