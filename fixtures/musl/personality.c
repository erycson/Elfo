// personality(2): what it answers, who takes it and what it changes.
#define _GNU_SOURCE
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/personality.h>
#include <sys/select.h>
#include <sys/syscall.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

static int errors;

static void check(const char *what, int ok) {
    printf("%s %s\n", what, ok ? "ok" : "FAILED");
    errors += !ok;
}

static long ask(void) { return syscall(SYS_personality, 0xffffffffUL); }

static void *other(void *arg) {
    (void)arg;
    long had = ask();
    personality(PER_LINUX);
    return (void *)had;
}

static unsigned long shown(void) {
    char text[32] = "";
    FILE *f = fopen("/proc/self/personality", "r");
    if (!f) return ~0UL;
    size_t n = fread(text, 1, sizeof text - 1, f);
    fclose(f);
    return n == 9 && text[8] == '\n' ? strtoul(text, NULL, 16) : ~0UL;
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "where")) {
        int local;
        void *map = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        printf("where %lx %p %p %p\n", ask(), (void *)&local, sbrk(0), map);
        return 0;
    }
    if (argc > 1) {
        // Twice, so that what the first program leaves does not change where the second one goes.
        personality(ADDR_NO_RANDOMIZE | READ_IMPLIES_EXEC);
        execl("/proc/self/exe", argv[0], strcmp(argv[1], "again") ? "again" : "where", NULL);
        return 1;
    }
    check("query", ask() == PER_LINUX && shown() == 0);
    check("set", personality(ADDR_NO_RANDOMIZE) == 0 && ask() == ADDR_NO_RANDOMIZE);
    check("proc", shown() == ADDR_NO_RANDOMIZE);
    check("high half", syscall(SYS_personality, 0x100000000UL | ADDR_NO_RANDOMIZE) == ADDR_NO_RANDOMIZE &&
                           ask() == ADDR_NO_RANDOMIZE);
    pthread_t t;
    void *had = NULL;
    pthread_create(&t, NULL, other, NULL);
    pthread_join(t, &had);
    check("thread", (long)had == ADDR_NO_RANDOMIZE && ask() == ADDR_NO_RANDOMIZE);
    int status = -1;
    if (fork() == 0) _exit(ask() == ADDR_NO_RANDOMIZE && shown() == ADDR_NO_RANDOMIZE ? 0 : 1);
    wait(&status);
    check("fork", status == 0);
    // Bits that no domain has are kept too.
    check("unknown", personality(0x12345678) == ADDR_NO_RANDOMIZE && ask() == 0x12345678);

    struct utsname u;
    personality(PER_LINUX);
    uname(&u);
    int minor = atoi(strchr(u.release, '.') + 1);
    char old[16];
    snprintf(old, sizeof old, "2.6.%d", minor + 60);
    check("machine", !strcmp(u.machine, "x86_64"));
    personality(PER_LINUX32 | UNAME26);
    uname(&u);
    check("uname", !strcmp(u.machine, "i686") && !strncmp(u.release, old, strlen(old)));
    personality(PER_LINUX);

    struct timeval tv = {0, 20000};
    personality(STICKY_TIMEOUTS);
    syscall(SYS_select, 0, NULL, NULL, NULL, &tv);
    int sticky = tv.tv_usec == 20000;
    personality(PER_LINUX);
    syscall(SYS_select, 0, NULL, NULL, NULL, &tv);
    check("timeouts", sticky && tv.tv_usec == 0);

    personality(READ_IMPLIES_EXEC);
    unsigned char *code = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memcpy(code, "\xb8\x07\x00\x00\x00\xc3", 6);
    check("exec", ((int (*)(void))code)() == 7);
    personality(PER_LINUX);
    puts(errors ? "FAILED" : "done");
    return errors != 0;
}
