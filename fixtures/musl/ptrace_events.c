// ptrace: the events of PTRACE_O_TRACE*, and the children and threads that are traced from birth.
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

#define ALL (PTRACE_O_TRACEFORK | PTRACE_O_TRACEVFORK | PTRACE_O_TRACECLONE | PTRACE_O_TRACEEXEC | \
             PTRACE_O_TRACEVFORKDONE | PTRACE_O_TRACEEXIT | PTRACE_O_TRACESYSGOOD)

static char *self;

static long trace(long request, pid_t pid, long addr, long data) {
    long r = syscall(SYS_ptrace, request, pid, addr, data);
    return r < 0 ? -errno : r;
}

static void *thread(void *p) {
    for (int i = 0; i < 3; i++)
        syscall(SYS_getppid);
    return p;
}

static void family(void) {
    int st;
    pid_t a = fork();
    if (!a) {
        syscall(SYS_getppid);
        _exit(3);
    }
    waitpid(a, &st, 0);
    if (!vfork())
        _exit(4);
    wait(&st);
    pthread_t t;
    pthread_create(&t, 0, thread, 0);
    pthread_join(t, 0);
    a = fork();
    if (!a) {
        kill(getpid(), SIGTERM);
        _exit(0);
    }
    waitpid(a, &st, 0);
    execl(self, self, "program", (char *)0);
}

// What each traced thread did, in the order they were heard of.
static struct {
    pid_t pid;
    int known, calls;
    char log[1024];
} all[16];
static int many;

static int who(pid_t pid) {
    for (int i = 0; i < many; i++)
        if (all[i].pid == pid)
            return i;
    all[many].pid = pid;
    return many++;
}

#define LOG(i, ...) snprintf(all[i].log + strlen(all[i].log), sizeof all[i].log - strlen(all[i].log), __VA_ARGS__)

static void follow(const char *what, int how) {
    static const char *names[] = {"", "fork", "vfork", "clone", "exec", "vfork done", "exit"};
    int st, count = 0;
    pid_t pid;
    while ((pid = waitpid(-1, &st, __WALL)) > 0) {
        int i = who(pid), sig = 0;
        if (WIFEXITED(st)) {
            LOG(i, " ended %d", WEXITSTATUS(st));
            continue;
        }
        if (WIFSIGNALED(st)) {
            LOG(i, " killed %d", WTERMSIG(st));
            continue;
        }
        int event = st >> 16, s = WSTOPSIG(st);
        if (s == (SIGTRAP | 0x80)) {
            struct user_regs_struct r;
            trace(PTRACE_GETREGS, pid, 0, (long)&r);
            if (r.orig_rax == SYS_getppid)
                all[i].calls++;
        } else if (event == PTRACE_EVENT_STOP) {
            LOG(i, " stop %d", s);
        } else if (event) {
            unsigned long m = 0;
            siginfo_t f;
            struct user_regs_struct r;
            trace(PTRACE_GETEVENTMSG, pid, 0, (long)&m);
            trace(PTRACE_GETSIGINFO, pid, 0, (long)&f);
            trace(PTRACE_GETREGS, pid, 0, (long)&r);
            LOG(i, " %s", names[event]);
            if (event == PTRACE_EVENT_EXIT)
                LOG(i, " %lx", m);
            else if (event == PTRACE_EVENT_EXEC)
                LOG(i, " %s", m == (unsigned long)pid ? "itself" : "another");
            else
                LOG(i, " #%d of %lld", who(m), (long long)r.orig_rax);
            if (event < PTRACE_EVENT_EXEC && (long)r.rax != -ENOSYS)
                LOG(i, " rax %lld", (long long)r.rax);
            if (f.si_code != (SIGTRAP | event << 8) || s != SIGTRAP)
                LOG(i, " code %x", f.si_code);
        } else {
            LOG(i, " signal %d", s);
            // The first stop of one that is traced from birth, and the one of `start`.
            if (s != SIGSTOP && s != SIGTRAP)
                sig = s;
        }
        if (count++ > 2000) {
            LOG(i, " too many");
            break;
        }
        trace(how, pid, 0, sig);
    }
    printf("%s\n", what);
    for (int i = 0; i < many; i++) {
        printf(" %d:%s", i, all[i].log);
        if (all[i].calls)
            printf(" calls %d", all[i].calls);
        printf("\n");
    }
    fflush(stdout);
    memset(all, 0, sizeof all);
    many = 0;
}

static pid_t start(void (*what)(void)) {
    fflush(stdout);
    pid_t pid = fork();
    if (!pid) {
        trace(PTRACE_TRACEME, 0, 0, 0);
        kill(getpid(), SIGSTOP);
        what();
        _exit(9);
    }
    int st;
    waitpid(pid, &st, __WALL);
    return pid;
}

static void family_by_exec(void) { execl(self, self, "program", (char *)0); }

static volatile int made;

// Once the clone is over: before that, `execve` may end the first thread before it tells of it.
static void *execs(void *p) {
    while (!made)
        usleep(1000);
    execl(self, self, "program", (char *)0);
    return p;
}

static void from_thread(void) {
    pthread_t t;
    pthread_create(&t, 0, execs, 0);
    made = 1;
    for (;;)
        pause();
}

static void asks(void) {
    int st;
    if (!syscall(SYS_clone, CLONE_PTRACE | SIGCHLD, 0, 0, 0, 0))
        _exit(5);
    wait(&st);
    if (!syscall(SYS_clone, CLONE_UNTRACED | SIGCHLD, 0, 0, 0, 0))
        _exit(6);
    wait(&st);
    _exit(WEXITSTATUS(st));
}

int main(int argc, char **argv) {
    self = argv[0];
    if (argc > 1)
        return 7;
    pid_t pid = start(family);
    who(pid);
    printf("bad %ld", trace(PTRACE_SETOPTIONS, pid, 0, 1 << 25));
    printf(" options %ld\n", trace(PTRACE_SETOPTIONS, pid, 0, ALL));
    trace(PTRACE_CONT, pid, 0, 0);
    follow("continued", PTRACE_CONT);

    pid = start(family);
    who(pid);
    trace(PTRACE_SETOPTIONS, pid, 0, ALL & ~PTRACE_O_TRACEEXIT);
    trace(PTRACE_SYSCALL, pid, 0, 0);
    follow("by calls", PTRACE_SYSCALL);

    // No events: the children are nobody's, and `execve` is told with a signal.
    pid = start(family);
    who(pid);
    trace(PTRACE_CONT, pid, 0, 0);
    follow("alone", PTRACE_CONT);

    int p[2];
    char c;
    pipe(p);
    fflush(stdout);
    pid = fork();
    if (!pid) {
        read(p[0], &c, 1);
        family();
    }
    who(pid);
    printf("seize %ld\n", trace(PTRACE_SEIZE, pid, 0, ALL));
    write(p[1], "x", 1);
    follow("seized", PTRACE_CONT);

    pid = start(family_by_exec);
    who(pid);
    trace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACEEXEC);
    trace(PTRACE_CONT, pid, 0, 0);
    follow("program", PTRACE_CONT);

    pid = start(from_thread);
    who(pid);
    trace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACEEXEC | PTRACE_O_TRACECLONE);
    trace(PTRACE_CONT, pid, 0, 0);
    follow("program of a thread", PTRACE_CONT);

    pid = start(asks);
    who(pid);
    trace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACEFORK);
    trace(PTRACE_CONT, pid, 0, 0);
    follow("asked for", PTRACE_CONT);
    return 0;
}
