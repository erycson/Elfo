// Virtual permissions: "create" sets modes and owners; "read" shows what persisted; "fork" checks
// that a child sees (and sets) permissions of the tree; "race" creates from two processes at once.
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void show(const char *p) {
    struct stat s;
    if (lstat(p, &s) < 0) { printf("%s=error\n", p); return; }
    printf("%s=%o %u %u\n", p, s.st_mode & 07777, s.st_uid, s.st_gid);
}

// Two processes of the same user create at once: what one just made is already theirs, never a
// root folder or file that the other may not write (PostgreSQL's parallel workers depend on it).
static int race(int rounds) {
    mkdir("/race", 0777);
    chmod("/race", 0777);
    if (setgid(1000) || setuid(999)) return 3;
    _Atomic int *turn = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pid_t p = fork();
    int me = p == 0, refused = 0;
    char dir[64], sub[80], file[64];
    for (int i = 0; i < rounds; i++) {
        snprintf(dir, sizeof dir, "/race/d%d", i);
        snprintf(sub, sizeof sub, "%s/%d", dir, me);
        snprintf(file, sizeof file, "/race/f%d", i);
        atomic_fetch_add(turn, 1);
        while (atomic_load(turn) < 2 * i + 2) sched_yield();
        if (mkdir(sub, 0700) < 0) {
            mkdir(dir, 0700);
            if (mkdir(sub, 0700) < 0 && errno != EEXIST) { refused++; fprintf(stderr, "mkdir %s: %d\n", sub, errno); }
        }
        if (me) {
            close(open(file, O_CREAT | O_WRONLY, 0600));
        } else {
            int f;
            while ((f = open(file, O_WRONLY)) < 0 && errno == ENOENT) sched_yield();
            if (f < 0) { refused++; fprintf(stderr, "open %s: %d\n", file, errno); }
            else close(f);
        }
    }
    if (me) _exit(refused > 255 ? 255 : refused);
    int st;
    waitpid(p, &st, 0);
    printf("refused=%d\n", refused + WEXITSTATUS(st));
    return 0;
}

// The same between two containers that share a root: one makes a file, the other opens it as
// soon as its name is there.
static int across(int make) {
    if (setgid(1000) || setuid(999)) return 3;
    if (make) return close(open("/race/across", O_CREAT | O_EXCL | O_WRONLY, 0600)) ? 4 : 0;
    time_t until = time(0) + 60;
    int f;
    while ((f = open("/race/across", O_WRONLY)) < 0 && errno == ENOENT && time(0) < until)
        sched_yield();
    printf("open=%d\n", f < 0 ? errno : 0);
    return 0;
}

// Every kind of new name is born its creator's, with the mode asked for.
static int names(void) {
    mkdir("/names", 0777);
    chmod("/names", 0777);
    if (setgid(1000) || setuid(999)) return 3;
    struct sockaddr_un a = {.sun_family = AF_UNIX, .sun_path = "/names/sock"};
    if (mknod("/names/file", S_IFREG | 0600, 0) || mkfifo("/names/pipe", 0600) ||
        bind(socket(AF_UNIX, SOCK_STREAM, 0), (struct sockaddr *)&a, sizeof a) ||
        symlink("file", "/names/link"))
        return 4;
    const char *l[] = {"/names/file", "/names/pipe", "/names/sock", "/names/link"};
    for (unsigned i = 0; i < sizeof l / sizeof *l; i++) show(l[i]);
    return 0;
}

// Connecting to a socket takes write permission on its file.
static int connecting(void) {
    struct sockaddr_un a = {.sun_family = AF_UNIX, .sun_path = "/sock"};
    int l = socket(AF_UNIX, SOCK_STREAM, 0);
    if (bind(l, (struct sockaddr *)&a, sizeof a) || listen(l, 8)) return 3;
    const int modes[] = {0755, 0757};
    for (int i = 0; i < 2; i++) {
        chmod("/sock", modes[i]);
        pid_t p = fork();
        if (p == 0) {
            if (setgid(1000) || setuid(999)) _exit(255);
            int s = socket(AF_UNIX, SOCK_STREAM, 0);
            _exit(connect(s, (struct sockaddr *)&a, sizeof a) ? errno : 0);
        }
        int st;
        waitpid(p, &st, 0);
        printf("connect=%d\n", WEXITSTATUS(st));
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    umask(022);
    if (!strcmp(argv[1], "create")) {
        int fd = open("/private", O_CREAT | O_WRONLY, 0600);
        close(fd);
        fd = open("/common", O_CREAT | O_WRONLY, 0644);
        close(fd);
        fd = open("/exec", O_CREAT | O_WRONLY, 0755);
        close(fd);
        mkdir("/dir700", 0700);
        mkdir("/dir755", 0755);
        mkfifo("/fifo", 0640);
        fd = open("/owner", O_CREAT | O_WRONLY, 0644);
        close(fd);
        chown("/owner", 1000, 100);
        chmod("/exec", 04711);
        rename("/private", "/renamed");
        link("/common", "/hard");
        chmod("/hard", 0444);
    } else if (!strcmp(argv[1], "missing")) {
        // As another user: what is not there is ENOENT; creating in a root folder is EACCES.
        mkdir("/etc", 0755);
        if (setgid(1000) || setuid(999)) return 3;
        int r = open("/etc/nope", O_RDONLY);
        printf("read=%d\n", r < 0 ? errno : 0);
        r = open("/etc/new", O_CREAT | O_WRONLY, 0644);
        printf("create=%d\n", r < 0 ? errno : 0);
        // A folder that exists is EEXIST even where creating would not be allowed.
        r = mkdir("/etc", 0755);
        printf("mkdir=%d\n", r < 0 ? errno : 0);
    } else if (!strcmp(argv[1], "read")) {
        const char *l[] = {"/renamed", "/common", "/hard", "/exec", "/dir700", "/dir755", "/fifo", "/owner"};
        for (unsigned i = 0; i < sizeof l / sizeof *l; i++) show(l[i]);
    } else if (!strcmp(argv[1], "socket")) {
        return connecting();
    } else if (!strcmp(argv[1], "race")) {
        return race(argc > 2 ? atoi(argv[2]) : 300);
    } else if (!strcmp(argv[1], "prepare")) {
        mkdir("/race", 0777);
        chmod("/race", 0777);
    } else if (!strcmp(argv[1], "make") || !strcmp(argv[1], "take")) {
        return across(!strcmp(argv[1], "make"));
    } else if (!strcmp(argv[1], "names")) {
        return names();
    } else if (!strcmp(argv[1], "fork")) {
        int fd = open("/f", O_CREAT | O_WRONLY, 0640);
        close(fd);
        pid_t p = fork();
        if (p == 0) { chmod("/f", 0600); chown("/f", 5, 6); _exit(0); }
        int st;
        waitpid(p, &st, 0);
        show("/f");
    }
    return 0;
}
