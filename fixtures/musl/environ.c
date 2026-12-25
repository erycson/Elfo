// The strings a program starts with. No argument: the environment as it came, one per line.
//   stretch  arguments and environment follow one another; then takes over the memory of the
//            arguments for a title, as libuv does, and runs itself with another PATH
//   around   what is next to the stack cannot be touched
//   past     writes past the end of the stack, which must end the program
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

extern char **environ;
static sigjmp_buf back;

static void fault(int s) {
    (void)s;
    siglongjmp(back, 1);
}

static void dump(void) {
    for (char **e = environ; *e; e++) puts(*e);
}

static void stack(unsigned long *low, unsigned long *high) {
    char line[256];
    FILE *f = fopen("/proc/self/maps", "r");
    while (f && fgets(line, sizeof line, f))
        if (strstr(line, "[stack]") && sscanf(line, "%lx-%lx", low, high) == 2) return;
    puts("no stack in the maps");
    exit(2);
}

static int follow(char **list, char *at) {
    for (; *list; at = *list + strlen(*list) + 1, list++)
        if (*list != at) return 0;
    return 1;
}

static int stretch(char **argv) {
    int n = 0;
    while (argv[n]) n++;
    char *end = argv[n - 1] + strlen(argv[n - 1]) + 1;
    if (!follow(argv, argv[0]) || !follow(environ, end)) {
        puts("the strings are not one stretch");
        return 1;
    }
    static char self[256];
    snprintf(self, sizeof self, "%s", argv[0]);
    memset(argv[0], 0, end - argv[0]);
    puts("before:");
    dump();
    puts("after:");
    fflush(stdout);
    // As npm does: the PATH in place, a variable more, one less.
    setenv("PATH", "/of/the/script:/bin", 1);
    setenv("ADDED", "yes", 1);
    unsetenv("GONE");
    char *args[] = {self, NULL};
    execve(self, args, environ);
    perror("execve");
    return 1;
}

static int touches(unsigned long at) {
    if (sigsetjmp(back, 1)) return 0;
    (void)*(volatile char *)at;
    return 1;
}

int main(int argc, char **argv) {
    unsigned long low = 0, high = 0;
    if (argc < 2) {
        dump();
        return 0;
    }
    if (!strcmp(argv[1], "stretch")) return stretch(argv);
    stack(&low, &high);
    if (!strcmp(argv[1], "around")) {
        signal(SIGSEGV, fault);
        int below = touches(low - 1), above = touches(high), far = touches(high + 4096);
        printf("below %d above %d far %d\n", below, above, far);
        return below | above | far;
    }
    if (!strcmp(argv[1], "past")) {
        memset((char *)high, 0, 128);
        puts("written past the stack");
        return 0;
    }
    return 2;
}
