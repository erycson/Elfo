// Code of an image that several processes map: each one sees it whole, with its system calls,
// and what one writes to its private copy is seen by no other.
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGES 40
#define PAGE 4096

// One getpid() in each page, page-aligned from `calls` on.
__asm__(".text\n"
        ".balign 4096\n"
        ".globl calls\n"
        "calls:\n"
        ".rept 40\n"
        "movl $39, %eax\n"
        "syscall\n"
        "ret\n"
        ".balign 4096\n"
        ".endr\n");
extern char calls[];

static void expect(int ok, const char *what, int i) {
    if (!ok) {
        printf("child: %s %d\n", what, i);
        fflush(stdout);
        _exit(1);
    }
}

static void all_answer(char *at, int from, int to) {
    for (int i = from; i < to; i++)
        expect(((long (*)(void))(at + i * PAGE))() == getpid(), "getpid", i);
}

static void child(int fd) {
    // The whole file, as a loader does: its code is where the program headers say.
    long size = lseek(fd, 0, SEEK_END);
    char *base = mmap(0, size, PROT_READ | PROT_EXEC, MAP_PRIVATE, fd, 0);
    expect(base != MAP_FAILED, "mmap", 0);
    char *at = 0;
    for (char *p = base; p + PAGE <= base + size; p += PAGE)
        if (*(unsigned char *)p == *(unsigned char *)calls && !memcmp(p + 7, calls + 7, 100)) {
            at = p;
            break;
        }
    expect(at != 0, "code not found", 0);
    all_answer(at, 0, PAGES);
    pid_t pid = fork();
    if (pid == 0) {
        all_answer(at, 0, PAGES);
        _exit(0);
    }
    int st;
    expect(waitpid(pid, &st, 0) == pid && st == 0, "grandchild", st);
    // Private: a return of another value in the place of page 3.
    static const unsigned char other[] = {0xb8, 7, 0, 0, 0, 0xc3};
    expect(!mprotect(at + 3 * PAGE, PAGE, PROT_READ | PROT_WRITE), "mprotect", 0);
    memcpy(at + 3 * PAGE, other, sizeof other);
    expect(!mprotect(at + 3 * PAGE, PAGE, PROT_READ | PROT_EXEC), "mprotect", 1);
    expect(((long (*)(void))(at + 3 * PAGE))() == 7, "changed page", 3);
    all_answer(at, 0, 3);
    all_answer(at, 4, PAGES);
    // A hole in the middle leaves both sides.
    expect(!munmap(at + 10 * PAGE, 4 * PAGE), "munmap", 10);
    all_answer(at, 4, 10);
    all_answer(at, 14, PAGES);
    expect(!munmap(base, size), "munmap", 0);
    // Again in the same process, over the place just left.
    char *again = mmap(base, size, PROT_READ | PROT_EXEC, MAP_PRIVATE | MAP_FIXED, fd, 0);
    expect(again == base, "mmap", 1);
    all_answer(at, 0, PAGES);
    _exit(0);
}

int main(int argc, char **argv) {
    int fd = open(argv[0], O_RDONLY), bad = 0;
    for (int round = 0; round < 4; round++) {
        int many = round < 2 ? 1 : 6;
        fflush(stdout);
        for (int i = 0; i < many; i++)
            if (fork() == 0)
                child(fd);
        int st;
        while (wait(&st) > 0)
            if (st) {
                printf("round %d: status %x\n", round, st);
                bad = 1;
            }
    }
    puts(bad ? "bad" : "ok");
    return bad;
}
