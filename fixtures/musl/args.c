#include <stdio.h>
#include <stdlib.h>

/* Checks that argv and the environment are passed to the guest through musl. */
int main(int argc, char **argv) {
    const char *env = getenv("LOADER_TEST_VAR");
    printf("argc=%d\n", argc);
    for (int i = 1; i < argc; i++) {
        printf("argv[%d]=%s\n", i, argv[i]);
    }
    printf("env=%s\n", env ? env : "(nil)");
    return argc - 1;
}
