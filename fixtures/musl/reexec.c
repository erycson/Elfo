/* execve of the program already in memory: the new one must find its memory as the file has it,
 * whatever the old one did to it. Each generation checks, spoils and runs itself again. */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096UL
#define GENERATIONS 8

static int initialized[3000] = {1, 2, 3};
static char zeroed[3 << 20];
static const char *const relocated[] = {"one", "two", "three"};
static __thread int tls = 7;

/* Alone on its page, so that spoiling the page takes nothing else with it. */
int answer(void);
__asm__(".pushsection .text, \"ax\"\n"
        ".balign 4096\n"
        "answer: mov $41, %eax\n"
        "ret\n"
        ".balign 4096\n"
        ".popsection\n");

static void *page_of(const void *p) { return (void *)((unsigned long)p & ~(PAGE - 1)); }

#define CHECK(c)                                                        \
    do {                                                                \
        if (!(c)) {                                                     \
            printf("FAILED %s in generation %d\n", #c, generation);     \
            exit(1);                                                    \
        }                                                               \
    } while (0)

static void check(int generation) {
    int (*volatile f)(void) = answer;
    CHECK(f() == 41);
    CHECK(initialized[0] == 1 && initialized[1] == 2 && initialized[2] == 3);
    CHECK(initialized[1500] == 0 && initialized[2999] == 0);
    for (size_t i = 0; i < sizeof zeroed; i += PAGE / 2)
        CHECK(zeroed[i] == 0);
    CHECK(strcmp(relocated[2], "three") == 0);
    CHECK(tls == 7);
    CHECK(syscall(SYS_getpid) == getpid());
}

static void spoil(int generation) {
    int (*volatile f)(void) = answer;
    memset(initialized, 0x5a, sizeof initialized);
    memset(zeroed, 0x5a, sizeof zeroed);
    tls = 9;
    switch (generation) {
    case 1: /* data left read-only */
        CHECK(mprotect(page_of(zeroed + 2 * PAGE), PAGE, PROT_READ) == 0);
        break;
    case 2: /* a page of data thrown away */
        CHECK(madvise(page_of(zeroed + 4 * PAGE), PAGE, MADV_DONTNEED) == 0);
        break;
    case 3: /* a hole in the data */
        CHECK(munmap(page_of(zeroed + 6 * PAGE), PAGE) == 0);
        break;
    case 4: /* other memory over the data */
        CHECK(mmap(page_of(zeroed + 8 * PAGE), PAGE, PROT_READ,
                   MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0) != MAP_FAILED);
        break;
    case 5: { /* its own code patched: mov eax, 13; ret */
        static const unsigned char other[] = {0xb8, 13, 0, 0, 0, 0xc3};
        CHECK(mprotect(page_of((void *)answer), PAGE, PROT_READ | PROT_WRITE | PROT_EXEC) == 0);
        memcpy((void *)answer, other, sizeof other);
        CHECK(f() == 13);
        break;
    }
    case 6: /* its own code gone */
        CHECK(munmap(page_of((void *)answer), PAGE) == 0);
        break;
    }
}

int main(int argc, char **argv) {
    int generation = argc > 1 ? atoi(argv[1]) : 0;
    check(generation);
    if (generation == GENERATIONS) {
        puts("done");
        return 0;
    }
    /* The same from a forked child, which leaves this one as it was. */
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        spoil(generation);
        execl("/proc/self/exe", argv[0], "8", (char *)0);
        _exit(2);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    check(generation);

    spoil(generation);
    char next[16];
    snprintf(next, sizeof next, "%d", generation + 1);
    fflush(stdout);
    execl(argv[0], argv[0], next, (char *)0);
    printf("FAILED execl in generation %d\n", generation);
    return 1;
}
