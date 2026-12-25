// Processes that use one name at the same moment. Eight of them create a file with O_APPEND and
// write to it: nothing is lost. Eight ask for a name nobody has with O_EXCL, mkdir, symlink and
// link: one gets it. One replaces a file by `rename` while another opens it: it is always there.
// Usage: append [FOLDER] [ROUNDS]
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

enum { PROCS = 8, WRITES = 20 };

// From here on, each race runs its processes for ROUNDS turns; what they see that no order of the
// operations explains is counted in memory they share.
struct seen {
    atomic_int bad, turn, stop;
};
static struct seen *seen;

// musl has no function for it.
static int rename_as(const char *from, const char *to, int flags) {
    return syscall(SYS_renameat2, AT_FDCWD, from, AT_FDCWD, to, flags);
}
enum { NOREPLACE = 1, EXCHANGE = 2 };

static int is(const char *path) {
    struct stat st;
    return lstat(path, &st) == 0;
}

static void put(const char *path, const char *text) {
    int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    write(fd, text, strlen(text));
    close(fd);
}

// Runs `f(i, rounds)` in `n` processes, waits for them and returns what they found wrong.
static int race(int n, int rounds, void (*f)(int, int)) {
    atomic_store(&seen->bad, 0);
    atomic_store(&seen->turn, 0);
    atomic_store(&seen->stop, 0);
    for (int i = 0; i < n; i++) {
        if (fork() == 0) {
            alarm(100);
            // All of them are there before the first goes on.
            atomic_fetch_add(&seen->turn, 1);
            while (atomic_load(&seen->turn) < n) sched_yield();
            f(i, rounds);
            _exit(0);
        }
    }
    int status, failed = 0;
    while (wait(&status) > 0) failed += status != 0;
    return atomic_load(&seen->bad) + failed * 1000000;
}

// Counts `x` if it is so, and says where and with what error: some take thousands of rounds.
#define BAD(x) \
    do { \
        if (x) { \
            fprintf(stderr, "%s: %s, errno %d\n", __func__, #x, errno); \
            atomic_fetch_add(&seen->bad, 1); \
        } \
    } while (0)

// A folder is removed only while empty: a file just made in it stays there.
static void folder_gone(int i, int rounds) {
    char name[32];
    snprintf(name, sizeof name, "d/f%d", i);
    for (int r = 0; r < rounds * 20; r++) {
        if (i < 2) {
            // While a file is known to be in it, the folder is there and cannot be made.
            int turn = atomic_load(&seen->turn), held = atomic_load(&seen->stop);
            int made = mkdir("d", 0755) == 0;
            BAD(made && held && turn == atomic_load(&seen->turn));
            sched_yield();
            rmdir("d");
        } else {
            int fd = i == 3 ? (mkdir(name, 0755) ? -1 : 100)
                     : i == 4 ? (symlink("x", name) ? -1 : 100)
                              : open(name, O_CREAT | O_EXCL | O_WRONLY, 0644);
            if (fd < 0) continue;
            atomic_fetch_add(&seen->stop, 1);
            BAD(!is(name));
            sched_yield();
            atomic_fetch_sub(&seen->stop, 1);
            atomic_fetch_add(&seen->turn, 1);
            BAD(i == 3 ? rmdir(name) : unlink(name));
            if (fd != 100) close(fd);
        }
    }
}

// A folder changes names with all it has: what is made in it is found under one or the other.
static void folder_moved(int i, int rounds) {
    char a[32], b[32];
    snprintf(a, sizeof a, "d/f%d", i);
    snprintf(b, sizeof b, "e/f%d", i);
    for (int r = 0; r < rounds * 20; r++) {
        if (i == 0) {
            rename("d", "e");
            rename("e", "d");
        } else {
            int fd = open(a, O_CREAT | O_EXCL | O_WRONLY, 0644);
            if (fd < 0) continue;
            close(fd);
            int tries = 0;
            while (unlink(a) && unlink(b) && ++tries < 2000) {}
            BAD(tries == 2000);
        }
    }
}

// A descriptor of the folder reaches it whatever its name.
static void by_descriptor(int i, int rounds) {
    char name[32];
    snprintf(name, sizeof name, "g%d", i);
    int d = open("d", O_RDONLY | O_DIRECTORY);
    while (i != 0 && d < 0) d = open("d", O_RDONLY | O_DIRECTORY);
    for (int r = 0; r < rounds * 20; r++) {
        if (i == 0) {
            rename("d", "e");
            rename("e", "d");
        } else {
            struct stat st;
            int fd = openat(d, name, O_CREAT | O_EXCL | O_WRONLY, 0644);
            BAD(fd < 0);
            close(fd);
            BAD(fstatat(d, name, &st, 0));
            BAD(unlinkat(d, name, 0));
        }
    }
}

// Each has a file of its own and gives it one name, which a single one gets; the others keep theirs.
static void without_replacing(int i, int rounds) {
    char name[32];
    snprintf(name, sizeof name, "own%d", i);
    for (int r = 0; r < rounds * 10; r++) {
        put(name, "x");
        if (rename_as(name, "one", NOREPLACE) == 0) {
            BAD(atomic_exchange(&seen->stop, 1));
            BAD(!is("one") || is(name));
            atomic_store(&seen->stop, 0);
            BAD(unlink("one"));
        } else {
            BAD(!is(name));
        }
    }
    unlink(name);
}

// Two names trade files, and two folders what they have: none of them is ever missing.
static void traded(int i, int rounds) {
    for (int r = 0; r < rounds * 20; r++) {
        if (i < 3) {
            if (rename_as("x", "y", EXCHANGE)) return;
            BAD(rename_as("p", "q", EXCHANGE));
        } else {
            BAD(!is("x"));
            BAD(!is("y"));
            BAD(!is("p/in"));
            BAD(!is("q/in"));
        }
    }
}

// Each of two folders is moved into the other: never both, or nobody would reach them.
static void crossing(int i, int rounds) {
    for (int r = 0; r < rounds * 20; r++) {
        if (i & 1) {
            if (rename("a", "b/a") == 0) BAD(rename("b/a", "a"));
        } else {
            if (rename("b", "a/b") == 0) BAD(rename("a/b", "b"));
        }
        BAD(rename("a", "a/x") == 0);
    }
}

// Names of one file come and go: at the end it counts those it has.
static void names_counted(int i, int rounds) {
    char name[16], other[16];
    srand(i + 1);
    for (int r = 0; r < rounds * 20; r++) {
        snprintf(name, sizeof name, "n%d", rand() % 6);
        snprintf(other, sizeof other, "n%d", rand() % 6);
        switch (rand() % 3) {
        case 0: link("base", name); break;
        case 1: unlink(name); break;
        default: rename(name, other);
        }
    }
}

static const char *kinds[] = {"fifo", "sock", "file", "gone", "void", "temp"};

// Of eight that ask for one name, or take one away, a single one does.
static int once(int kind, int i) {
    if (kind == 0) return mkfifo("fifo", 0644) == 0;
    if (kind == 1) {
        struct sockaddr_un at = {.sun_family = AF_UNIX, .sun_path = "sock"};
        int s = socket(AF_UNIX, SOCK_STREAM, 0);
        return bind(s, (void *)&at, sizeof at) == 0 && listen(s, 1) == 0;
    }
    if (kind == 2) return mknod("file", S_IFREG | 0644, 0) == 0;
    if (kind == 3) return unlink("gone") == 0;
    if (kind == 4) return rmdir("void") == 0;
    int fd = open(".", O_TMPFILE | O_WRONLY, 0644);
    // Not every filesystem has it.
    if (fd < 0) return i == 0;
    struct stat st = {0};
    char self[40];
    write(fd, "whole", 5);
    if (fstat(fd, &st) || st.st_nlink != 0) return 0;
    snprintf(self, sizeof self, "/proc/self/fd/%d", fd);
    if (linkat(AT_FDCWD, self, AT_FDCWD, "temp", AT_SYMLINK_FOLLOW)) return 0;
    return stat("temp", &st) == 0 && st.st_size == 5 && st.st_nlink == 1;
}

static void only_one(int kind, int rounds, int *wrong) {
    for (int r = 0; r < rounds; r++) {
        int go[2], won = 0, status;
        put("gone", "");
        mkdir("void", 0755);
        if (pipe(go)) return;
        for (int i = 0; i < PROCS; i++) {
            if (fork() == 0) {
                char c;
                close(go[1]);
                read(go[0], &c, 1);
                _exit(once(kind, i));
            }
        }
        close(go[0]);
        close(go[1]);
        while (wait(&status) > 0) won += WEXITSTATUS(status);
        *wrong += won != 1;
        unlink(kinds[kind]);
        rmdir("void");
    }
    unlink("gone");
}

// Whole records are appended while the file is emptied: no record is cut, nor written past the end.
static void emptied(int i, int rounds) {
    static char all[1 << 16];
    int fd = open("cut", O_CREAT | O_APPEND | O_RDWR, 0644);
    for (int r = 0; r < rounds * 20; r++) {
        if (i == 0) {
            BAD(truncate("cut", 0));
        } else if (i == 1) {
            close(open("cut", O_WRONLY | O_TRUNC));
        } else if (i == 2) {
            struct stat st;
            fstat(fd, &st);
            BAD(st.st_size % 5);
            ssize_t n = pread(fd, all, sizeof all - 1, 0);
            for (ssize_t k = 0; k + 5 <= n; k += 5) {
                if (memcmp(all + k, "line\n", 5)) {
                    BAD(1);
                    break;
                }
            }
        } else {
            BAD(write(fd, "line\n", 5) != 5);
        }
    }
}

// A page written over a file being emptied is there whole or not at all.
static void rewritten(int i, int rounds) {
    static char page[4096];
    memset(page, 'a', sizeof page);
    int fd = open("page", O_CREAT | O_RDWR, 0644);
    for (int r = 0; r < rounds * 20; r++) {
        struct stat st;
        if (i & 1) {
            close(open("page", O_WRONLY | O_TRUNC));
        } else {
            BAD(pwrite(fd, page, sizeof page, 0) != sizeof page);
        }
        fstat(fd, &st);
        BAD(st.st_size != 0 && st.st_size != sizeof page);
    }
}

// Processes that share one position write one after the other.
static int position;
static void in_turn(int i, int rounds) {
    (void)i;
    for (int r = 0; r < rounds * 5; r++) BAD(write(position, "line\n", 5) != 5);
}

// A listing has each name once, and all those that were there from beginning to end.
static void listed(int i, int rounds) {
    char name[32], other[32];
    for (int r = 0; r < rounds * 5; r++) {
        if (i & 1) {
            snprintf(name, sizeof name, "l/%dc%d", r % 7, i);
            snprintf(other, sizeof other, "l/%dm%d", r % 5, i);
            put(name, "");
            rename(name, other);
            unlink(other);
            continue;
        }
        int stay = 0, twice = 0, n = 0;
        static char got[256][32];
        DIR *d = opendir("l");
        for (struct dirent *e; d && (e = readdir(d)) && n < 256;) {
            stay += e->d_name[0] == 's';
            for (int k = 0; k < n; k++) twice += !strcmp(got[k], e->d_name);
            snprintf(got[n++], 32, "%.31s", e->d_name);
        }
        if (d) closedir(d);
        BAD(stay != 40 || twice);
    }
}

// What is open stays whole after its name is taken away, or given to another file.
static void kept_open(int i, int rounds) {
    char text[16], name[16];
    for (int r = 0; r < rounds * 10; r++) {
        if (i < 2) {
            snprintf(name, sizeof name, "k%d", i);
            snprintf(text, sizeof text, "%08d", r);
            put(name, text);
            if (r & 1) rename(name, "kept");
            else unlink("kept");
        } else {
            int fd = open("kept", O_RDONLY);
            if (fd < 0) continue;
            char one[9] = {0}, two[9] = {0};
            pread(fd, one, 8, 0);
            sched_yield();
            pread(fd, two, 8, 0);
            BAD(strlen(one) != 8 || strcmp(one, two));
            close(fd);
        }
    }
}

// Holds the lock of a lock file, which its last user takes away, and makes sure of being alone.
static int kind_of_lock;
static int take(int fd, int cmd) {
    struct flock l = {.l_type = cmd ? F_WRLCK : F_UNLCK, .l_whence = SEEK_SET};
    if (kind_of_lock == 0) return flock(fd, cmd ? LOCK_EX : LOCK_UN);
    return fcntl(fd, kind_of_lock == 1 ? F_SETLKW : F_OFD_SETLKW, &l);
}

static void alone(int i, int rounds) {
    for (int r = 0; r < rounds * 5; r++) {
        int fd = open("lock", O_CREAT | O_RDWR, 0644);
        struct stat mine, now;
        BAD(fd < 0);
        BAD(take(fd, 1));
        // Another may have taken the file away while this one waited.
        if (fstat(fd, &mine) || stat("lock", &now) || mine.st_ino != now.st_ino) {
            close(fd);
            continue;
        }
        BAD(atomic_exchange(&seen->stop, i + 1));
        int in = open("inside", O_CREAT | O_EXCL | O_WRONLY, 0644);
        BAD(in < 0);
        close(in);
        BAD(unlink("inside"));
        // Without the name, another can make the file again and have it at once.
        atomic_store(&seen->stop, 0);
        if ((r + i) % 3 == 0) unlink("lock");
        if (r & 1) take(fd, 0);
        close(fd);
    }
}

// What O_EXCL gives is a new file, also to read, whoever takes the name away meanwhile.
static void own_file(int i, int rounds) {
    char b[8];
    for (int r = 0; r < rounds * 20; r++) {
        int fd = open("ex", O_CREAT | O_EXCL | O_RDWR | (r & 1 ? O_APPEND : 0), 0644);
        if (fd < 0) {
            BAD(errno != EEXIST);
            if ((r + i) % 3 == 0) unlink("ex");
            continue;
        }
        BAD(read(fd, b, sizeof b) != 0);
        BAD(write(fd, "mine", 4) != 4);
        close(fd);
    }
}

// Files that short processes made one after the other: no two have one number, though Windows
// gives a process the number of one that ended.
static int same_number(int files) {
    char name[32];
    struct stat st;
    ino_t *all = calloc(files, sizeof *all);
    int same = 0;
    for (int i = 0; i < files; i++) {
        snprintf(name, sizeof name, "i%d", i);
        if (fork() == 0) {
            put(name, "");
            _exit(0);
        }
        wait(0);
        if (stat(name, &st)) return files;
        all[i] = st.st_ino;
        for (int k = 0; k < i; k++) same += all[k] == st.st_ino;
    }
    for (int i = 0; i < files; i++) {
        snprintf(name, sizeof name, "i%d", i);
        unlink(name);
    }
    free(all);
    return same;
}

static void operations(int rounds) {
    seen = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    int fd = open(".", O_TMPFILE | O_WRONLY, 0644);
    put("x", "x");
    put("y", "y");
    printf("can: tmpfile=%d exchange=%d\n", fd >= 0, rename_as("x", "y", EXCHANGE) == 0);
    close(fd);
    printf("rmdir=%d ", race(PROCS, rounds, folder_gone));
    rmdir("d");
    mkdir("d", 0755);
    printf("folder=%d ", race(4, rounds, folder_moved));
    printf("openat=%d ", race(4, rounds, by_descriptor));
    rename("e", "d");
    printf("left=%d ", rmdir("d"));
    printf("noreplace=%d ", race(PROCS, rounds, without_replacing));
    put("x", "x");
    put("y", "y");
    mkdir("p", 0755);
    mkdir("q", 0755);
    put("p/in", "");
    put("q/in", "");
    printf("exchange=%d ", race(6, rounds, traded));
    unlink("x"), unlink("y"), unlink("p/in"), unlink("q/in"), rmdir("p"), rmdir("q");
    mkdir("a", 0755);
    mkdir("b", 0755);
    printf("crossing=%d ", race(4, rounds, crossing));
    printf("lost=%d\n", (rmdir("a") != 0) + (rmdir("b") != 0));

    put("base", "");
    int bad = race(PROCS, rounds, names_counted);
    char name[32];
    struct stat st;
    stat("base", &st);
    int names = 1;
    for (int k = 0; k < 6; k++) {
        snprintf(name, sizeof name, "n%d", k);
        names += unlink(name) == 0;
    }
    printf("nlink=%d ", bad + (st.st_nlink != names));
    stat("base", &st);
    printf("nlink-after=%d ", st.st_nlink != 1);
    unlink("base");
    for (int k = 0; k < 6; k++) {
        int wrong = 0;
        only_one(k, rounds / 4 + 1, &wrong);
        printf("%s=%d ", kinds[k], wrong);
    }
    printf("\ntruncate=%d ", race(6, rounds, emptied));
    unlink("cut");
    printf("rewrite=%d ", race(4, rounds, rewritten));
    unlink("page");
    position = open("turn", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    bad = race(PROCS, rounds, in_turn);
    fstat(position, &st);
    printf("position=%d ", bad + (st.st_size != PROCS * rounds * 25));
    close(position);
    unlink("turn");
    mkdir("l", 0755);
    for (int k = 0; k < 40; k++) {
        snprintf(name, sizeof name, "l/%s%d", "s", k);
        put(name, "");
    }
    printf("readdir=%d ", race(4, rounds, listed));
    for (int k = 0; k < 40; k++) {
        snprintf(name, sizeof name, "l/%s%d", "s", k);
        unlink(name);
    }
    printf("list-left=%d ", rmdir("l"));
    printf("open=%d ", race(5, rounds, kept_open));
    unlink("kept"), unlink("k0"), unlink("k1");
    static const char *locks[] = {"flock", "fcntl", "ofd"};
    for (kind_of_lock = 0; kind_of_lock < 3; kind_of_lock++) {
        printf("%s=%d ", locks[kind_of_lock], race(PROCS, rounds, alone));
        unlink("lock"), unlink("inside");
    }
    printf("own=%d ", race(PROCS, rounds, own_file));
    unlink("ex");
    printf("inode=%d\n", same_number(rounds * 10));
}

int main(int argc, char **argv) {
    const char *dir = argc > 1 ? argv[1] : "/tmp";
    int rounds = argc > 2 ? atoi(argv[2]) : 100;
    int lost = 0, failed = 0, twice[4] = {0};
    if (chdir(dir)) return 1;
    close(open("src", O_CREAT | O_WRONLY, 0644));
    for (int r = 0; r < rounds; r++) {
        int go[2];
        if (pipe(go)) return 1;
        for (int i = 0; i < PROCS; i++) {
            if (fork() == 0) {
                char c;
                int won = 0, bad = 0;
                close(go[1]);
                read(go[0], &c, 1);
                int fd = open("log", O_CREAT | O_APPEND | O_WRONLY, 0644);
                for (int w = 0; w < WRITES; w++) bad |= write(fd, "line\n", 5) != 5;
                won |= open("excl", O_CREAT | O_EXCL | O_WRONLY, 0644) >= 0;
                won |= (mkdir("dir", 0755) == 0) << 1;
                won |= (symlink("src", "sym") == 0) << 2;
                won |= (link("src", "hard") == 0) << 3;
                _exit(bad << 4 | won);
            }
        }
        close(go[0]);
        close(go[1]);
        int winners[4] = {0};
        for (int i = 0; i < PROCS; i++) {
            int status = 0;
            wait(&status);
            int code = WIFEXITED(status) ? WEXITSTATUS(status) : 16;
            failed += code >> 4;
            for (int k = 0; k < 4; k++) winners[k] += code >> k & 1;
        }
        for (int k = 0; k < 4; k++) twice[k] += winners[k] != 1;
        struct stat st = {0};
        stat("log", &st);
        lost += st.st_size != PROCS * WRITES * 5;
        unlink("log");
        unlink("excl");
        rmdir("dir");
        unlink("sym");
        unlink("hard");
    }
    int gone = 0, status = 0;
    pid_t pid = fork();
    if (pid == 0) {
        for (int i = 0; i < rounds * 20; i++) {
            close(open("new", O_CREAT | O_WRONLY, 0644));
            if (rename("new", "src")) _exit(1);
        }
        _exit(0);
    }
    while (waitpid(pid, &status, WNOHANG) == 0) {
        int fd = open("src", O_RDONLY);
        gone += fd < 0;
        close(fd);
    }
    unlink("src");
    printf("lost=%d failed=%d excl=%d mkdir=%d symlink=%d link=%d gone=%d rename=%d\n", lost,
           failed, twice[0], twice[1], twice[2], twice[3], gone, status);
    fflush(stdout);
    setvbuf(stdout, 0, _IONBF, 0);
    operations(rounds);
    return 0;
}
