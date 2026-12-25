// Signals sent without pause to a thread that is in system calls: none of them may catch it
// halfway through one and end the process.
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <unistd.h>

static atomic_int got, done;
static pthread_t target;

static void on_signal(int s) {
    (void)s;
    atomic_fetch_add(&got, 1);
}

static void *storm(void *arg) {
    (void)arg;
    while (!atomic_load(&done))
        pthread_kill(target, SIGUSR1);
    return 0;
}

int main(int argc, char **argv) {
    int calls = argc > 1 ? atoi(argv[1]) : 100000;
    struct sigaction sa = {.sa_handler = on_signal, .sa_flags = SA_RESTART};
    sigaction(SIGUSR1, &sa, 0);
    target = pthread_self();
    pthread_t t;
    pthread_create(&t, 0, storm, 0);
    long pid = syscall(SYS_getpid);
    // Until one came: on a busy machine the other thread may not have started by the last call.
    for (int i = 0; i < calls || !atomic_load(&got); i++)
        if (syscall(SYS_getpid) != pid)
            return 1;
    atomic_store(&done, 1);
    pthread_join(t, 0);
    puts(atomic_load(&got) ? "ok" : "no signal");
    return 0;
}
