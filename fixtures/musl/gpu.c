// The card of a `--gpus` container, through the system call of Elfo's Vulkan driver: it creates
// an instance, lists the cards, then forks. The child gets no card, and still starts a thread.
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define ELFO_VULKAN 0x454c4601L

static long vulkan(long op, long function, const long *args) {
    long r = syscall(ELFO_VULKAN, op, function, args);
    return r == -1 ? -errno : r;
}

static int create_instance(long gipa, void **instance) {
    long named[16] = {0, (long)"vkCreateInstance"};
    long create = vulkan(1, gipa, named);
    // VkInstanceCreateInfo: all zero but its sType, which is 1.
    static long info[8] = {1};
    long args[16] = {(long)info, 0, (long)instance};
    return (int)vulkan(1, create, args);
}

// What loads the driver of the card, and with it the graphics libraries of Windows.
static int list_cards(long gipa, void *instance) {
    long named[16] = {(long)instance, (long)"vkEnumeratePhysicalDevices"};
    long list = vulkan(1, gipa, named);
    unsigned count = 0;
    long args[16] = {(long)instance, (long)&count};
    int r = (int)vulkan(1, list, args);
    return r == 0 && count > 0;
}

static void *thread(void *p) { return p; }

int main(int argc, char **argv) {
    // With an argument, all of it happens in a child of a process that never used the card.
    if (argc > 1) {
        pid_t child = fork();
        if (child != 0) {
            int status = 0;
            waitpid(child, &status, 0);
            return status != 0;
        }
    }
    long gipa = vulkan(0, 0, 0);
    if (gipa <= 0) {
        puts("no card");
        return 1;
    }
    void *instance = 0;
    int r = create_instance(gipa, &instance);
    printf("instance %d\n", r);
    if (r != 0 || !list_cards(gipa, instance)) {
        puts("no card");
        return 1;
    }
    fflush(stdout);
    pid_t child = fork();
    if (child == 0) {
        int failed = 0;
        for (int i = 0; i < 32; i++) {
            pthread_t t;
            failed |= pthread_create(&t, 0, thread, 0) || pthread_join(t, 0);
        }
        printf("child %d %ld %d\n", create_instance(gipa, &instance), vulkan(0, 0, 0), failed);
        return 0;
    }
    int status = 0;
    waitpid(child, &status, 0);
    printf("status %d\n", status);
    return 0;
}
