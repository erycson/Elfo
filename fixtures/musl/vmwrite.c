// process_vm_readv/writev honour the page protections of the target, as Linux does (unlike
// ptrace POKE and /proc/pid/mem, which force their way into read-only private pages), and code
// written by them into writable and executable memory has its system calls translated.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096UL
#define LARGE (32UL << 20)

// mov eax, 7; ret
static const unsigned char SEVEN[] = {0xb8, 7, 0, 0, 0, 0xc3};
// mov eax, 39 (getpid); syscall; ret
static const unsigned char GETPID[] = {0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0xc3};

struct area {
    unsigned char *rx;       // r-x, with SEVEN
    unsigned char *ro;       // r--, 'o'
    unsigned char *none;     // PROT_NONE
    unsigned char *rw;       // rw-, 'w'
    unsigned char *edge;     // a rw- page followed by a r-- page
    unsigned char *hole;     // rw- page followed by a PROT_NONE page
    unsigned char *ran;      // rwx, run before it is written
    unsigned char *fresh;    // rwx, never run before it is written
    unsigned char *large;    // rwx, so long that it is only committed as used
    unsigned char *unmapped; // nothing there
};

static unsigned char *map(size_t len, int prot, int fill) {
    unsigned char *p = mmap(0, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) {
        perror("mmap");
        exit(1);
    }
    memset(p, fill, len);
    if (mprotect(p, len, prot)) {
        perror("mprotect");
        exit(1);
    }
    return p;
}

static int call(unsigned char *code) { return ((int (*)(void))code)(); }

// The result of a call: the bytes done, or minus the errno.
static long done(long r) { return r < 0 ? -errno : r; }

static long put_v(pid_t pid, const void *from, size_t n, void *to) {
    struct iovec l = {(void *)from, n}, r = {to, n};
    return done(process_vm_writev(pid, &l, 1, &r, 1, 0));
}

static long get_v(pid_t pid, void *into, size_t n, const void *from) {
    struct iovec l = {into, n}, r = {(void *)from, n};
    return done(process_vm_readv(pid, &l, 1, &r, 1, 0));
}

static void setup(struct area *a) {
    a->rx = map(PAGE, PROT_READ | PROT_WRITE, 0);
    memcpy(a->rx, SEVEN, sizeof SEVEN);
    mprotect(a->rx, PAGE, PROT_READ | PROT_EXEC);
    a->ro = map(PAGE, PROT_READ, 'o');
    a->none = map(PAGE, PROT_NONE, 'n');
    a->rw = map(PAGE, PROT_READ | PROT_WRITE, 'w');
    a->edge = map(2 * PAGE, PROT_READ | PROT_WRITE, 'e');
    mprotect(a->edge + PAGE, PAGE, PROT_READ);
    a->hole = map(2 * PAGE, PROT_READ | PROT_WRITE, 'h');
    mprotect(a->hole + PAGE, PAGE, PROT_NONE);
    a->ran = map(PAGE, PROT_READ | PROT_WRITE | PROT_EXEC, 0);
    memcpy(a->ran, SEVEN, sizeof SEVEN);
    a->fresh = map(PAGE, PROT_READ | PROT_WRITE | PROT_EXEC, 0);
    a->large = mmap(0, LARGE, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    mprotect(a->large, LARGE, PROT_READ | PROT_WRITE | PROT_EXEC);
    a->unmapped = map(PAGE, PROT_READ | PROT_WRITE, 0);
    munmap(a->unmapped, PAGE);
}

// The accesses of `pid` (this process or a child with the same areas), except to code.
static void accesses(const char *who, pid_t pid, struct area *a) {
    unsigned char mine[256], back[256];
    memset(mine, 'x', sizeof mine);
    void *text = (void *)setup;
    printf("%s text write %ld\n", who, put_v(pid, mine, 4, text));
    printf("%s text read %ld\n", who, get_v(pid, back, 4, text));
    printf("%s r-x write %ld\n", who, put_v(pid, mine, 4, a->rx));
    long r = get_v(pid, back, sizeof SEVEN, a->rx);
    printf("%s r-x read %ld same %d\n", who, r, !memcmp(back, SEVEN, sizeof SEVEN));
    printf("%s r-- write %ld\n", who, put_v(pid, mine, 4, a->ro));
    r = get_v(pid, back, 4, a->ro);
    printf("%s r-- read %ld %.4s\n", who, r, back);
    printf("%s none write %ld\n", who, put_v(pid, mine, 4, a->none));
    printf("%s none read %ld\n", who, get_v(pid, back, 4, a->none));
    printf("%s unmapped write %ld\n", who, put_v(pid, mine, 4, a->unmapped));
    printf("%s unmapped read %ld\n", who, get_v(pid, back, 4, a->unmapped));
    printf("%s rw- write %ld", who, put_v(pid, "abcd", 4, a->rw));
    r = get_v(pid, back, 4, a->rw);
    printf(" read %ld %.4s\n", r, back);

    // One element over the end of what may be written: what is before goes.
    printf("%s straddle write %ld", who, put_v(pid, mine, 100, a->edge + PAGE - 40));
    r = get_v(pid, back, 100, a->edge + PAGE - 40);
    printf(" read %ld %c%c%c\n", r, back[0], back[39], back[40]);
    printf("%s straddle none read %ld\n", who, get_v(pid, back, 100, a->hole + PAGE - 30));
    // Several elements: those before the bad one count, those after it are not tried.
    struct iovec local = {mine, 30};
    struct iovec remote[3] = {{a->rw + 100, 10}, {a->ro, 10}, {a->rw + 200, 10}};
    r = done(process_vm_writev(pid, &local, 1, remote, 3, 0));
    get_v(pid, back, 1, a->rw + 200);
    printf("%s vectors write %ld after %c\n", who, r, back[0]);

    printf("%s local unreadable %ld\n", who, put_v(pid, a->none, 4, a->rw));
    printf("%s local unwritable %ld\n", who, get_v(pid, a->ro, 4, a->rw));
    printf("%s large read %ld", who, get_v(pid, back, 4, a->large + LARGE / 2));
    printf(" zero %d\n", !(back[0] | back[1] | back[2] | back[3]));
}

// Writes code with a system call by process_vm_writev, to be run by the owner of the memory.
static void patch(const char *who, pid_t pid, struct area *a) {
    long r = put_v(pid, GETPID, sizeof GETPID, a->ran);
    long f = put_v(pid, GETPID, sizeof GETPID, a->fresh);
    long l = put_v(pid, GETPID, sizeof GETPID, a->large + LARGE - PAGE);
    printf("%s rwx write %ld %ld %ld\n", who, r, f, l);
}

static void run(const char *who, struct area *a) {
    pid_t me = getpid();
    printf("%s rwx run %d %d %d\n", who, call(a->ran) == me, call(a->fresh) == me,
           call(a->large + LARGE - PAGE) == me);
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0);
    alarm(60);
    struct area a;
    setup(&a);
    printf("ran before %d\n", call(a.ran));

    // A child with the same memory, which has run the page about to be written.
    int ready[2], go[2];
    if (pipe(ready) || pipe(go))
        return 1;
    pid_t child = fork();
    if (child == 0) {
        char c = (char)call(a.ran);
        write(ready[1], &c, 1);
        read(go[0], &c, 1);
        run("child", &a);
        // The stopped one below.
        for (;;)
            pause();
    }
    char c;
    if (read(ready[0], &c, 1) != 1)
        return 1;
    accesses("child", child, &a);
    patch("child", child, &a);
    write(go[1], &c, 1);

    accesses("self", getpid(), &a);
    patch("self", getpid(), &a);
    run("self", &a);

    // Once the child has run the code, stopped it is read and written as before.
    unsigned char back[8];
    for (int i = 0; i < 2000; i++) {
        usleep(5000);
        if (get_v(child, back, 1, a.rw) == 1)
            break;
    }
    usleep(300000);
    kill(child, SIGSTOP);
    int status;
    waitpid(child, &status, WUNTRACED);
    printf("stopped r-x write %ld\n", put_v(child, "x", 1, a.rx));
    long r = put_v(child, "stop", 4, a.rw);
    long g = get_v(child, back, 4, a.rw);
    printf("stopped rw- write %ld read %ld %.4s\n", r, g, back);
    kill(child, SIGKILL);
    waitpid(child, &status, 0);
    printf("dead %ld\n", get_v(child, back, 1, a.rw));

    printf("no such pid %ld\n", get_v(999999, back, 1, a.rw));
    printf("nothing %ld\n", get_v(999999, back, 0, a.rw));
    struct iovec one = {back, 1};
    printf("flags %ld\n", done(process_vm_readv(getpid(), &one, 1, &one, 1, 1)));

    // Another user may not reach into this process.
    pid_t parent = getpid();
    child = fork();
    if (child == 0) {
        if (setgid(1000) || setuid(1000))
            _exit(1);
        printf("other user read %ld\n", get_v(parent, back, 1, a.rw));
        printf("other user write %ld\n", put_v(parent, "x", 1, a.rw));
        _exit(0);
    }
    waitpid(child, &status, 0);
    return 0;
}
