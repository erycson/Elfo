// Memory as Linux gives it: the heap grown again after `brk` shrank it holds zeros, and there is
// room for more mappings than the loader's first arena has.
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

int main(void) {
    uintptr_t start = (uintptr_t)syscall(SYS_brk, 0);
    char *heap = (char *)((start + 4095) & ~(uintptr_t)4095);
    syscall(SYS_brk, heap + 65536);
    heap[8192] = 42;
    syscall(SYS_brk, heap + 4096);
    syscall(SYS_brk, heap + 65536);
    printf("heap %d\n", heap[8192]);

    size_t gib = (size_t)1 << 30;
    int mapped = 0;
    for (int i = 0; i < 5; i++) {
        char *p = mmap(0, 3 * gib, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
        if (p == MAP_FAILED) break;
        if (mprotect(p, 4096, PROT_READ | PROT_WRITE)) break;
        p[0] = 1;
        mapped += p[0];
    }
    printf("mapped %d\n", mapped);
    return 0;
}
