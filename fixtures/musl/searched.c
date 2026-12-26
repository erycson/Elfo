// What a user finds below a folder that they may not search (`may_lookup` of Linux).
//   searched BASE: prints, for the calls that name something there, what each answers.
//   searched: where it is, and whether it can look there.
//   searched replaced BASE: whether a user goes through BASE/open, until somebody outside puts
//   the closed BASE/shut in its place.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *said(long r) {
    if (r >= 0)
        return "ok";
    switch (errno) {
    case EACCES: return "EACCES";
    case ENOENT: return "ENOENT";
    case ENOTDIR: return "ENOTDIR";
    case EPERM: return "EPERM";
    case EEXIST: return "EEXIST";
    }
    return strerror(errno);
}
#define SAY(what, call) (errno = 0, printf(" %s=%s", what, said(call)))

static void make(const char *name, const char *text) {
    int fd = open(name, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0 || write(fd, text, strlen(text)) < 0)
        perror(name);
    close(fd);
}

static int connected(const char *name) {
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    strncpy(a.sun_path, name, sizeof a.sun_path - 1);
    int s = socket(AF_UNIX, SOCK_STREAM, 0), r = connect(s, (void *)&a, sizeof a), e = errno;
    close(s);
    errno = e;
    return r;
}

static int run(const char *name) {
    int st;
    pid_t p = fork();
    if (p == 0) {
        execl(name, name, (char *)0);
        _exit(errno);
    }
    waitpid(p, &st, 0);
    errno = WEXITSTATUS(st);
    return errno ? -1 : 0;
}

// In the user, whose current folder is secret/sub, and with a descriptor of each folder.
static void look(int secret, int sub) {
    struct stat s;
    struct statx x;
    char b[64];
    const char *base = "../..";
    char to[256];
    getcwd(to, sizeof to);
    char *end = strstr(to, "/secret/sub");
    if (end)
        *end = 0;
    base = to;
    char n[16][300];
    const char *names[] = {"secret/file", "secret/none", "open/in", "open/../secret/file", "secret/../open/file",
                           "secret/link", "secret/.", "secret", "secret/", "open/file"};
    for (int i = 0; i < 10; i++)
        snprintf(n[i], sizeof n[i], "%s/%s", base, names[i]);
    printf(" stat:");
    for (int i = 0; i < 10; i++)
        SAY(names[i], stat(n[i], &s));
    printf("\n lstat:");
    SAY("secret/link", lstat(n[5], &s));
    SAY("open/in", lstat(n[2], &s));
    printf("\n secret/file:");
    SAY("open", open(n[0], O_RDONLY));
    SAY("path", open(n[0], O_PATH));
    SAY("create", open(n[1], O_CREAT | O_WRONLY, 0600));
    SAY("access", access(n[0], F_OK));
    SAY("statx", statx(AT_FDCWD, n[0], 0, STATX_ALL, &x));
    SAY("truncate", truncate(n[0], 0));
    SAY("chmod", chmod(n[0], 0600));
    SAY("chown", chown(n[0], 1, 1));
    SAY("utime", utimensat(AT_FDCWD, n[0], 0, 0));
    SAY("unlink", unlink(n[0]));
    SAY("rename", rename(n[0], n[1]));
    SAY("link", link(n[0], n[1]));
    SAY("symlink", symlink("x", n[1]));
    SAY("mkdir", mkdir(n[1], 0700));
    SAY("rmdir", rmdir(n[0]));
    SAY("mknod", mknod(n[1], S_IFREG | 0600, 0));
    SAY("exec", run(n[0]));
    SAY("connect", connected(n[0]));
    SAY("readlink", readlink(n[5], b, sizeof b));
    printf("\n from where it is:");
    SAY("x", stat("x", &s));
    SAY("open x", open("x", O_RDONLY));
    SAY(".", stat(".", &s));
    SAY("..", stat("..", &s));
    SAY("../file", stat("../file", &s));
    printf("\n from a descriptor:");
    SAY("secret,file", fstatat(secret, "file", &s, 0));
    SAY("secret,itself", fstatat(secret, "", &s, AT_EMPTY_PATH));
    SAY("sub,x", fstatat(sub, "x", &s, 0));
    SAY("sub,open x", openat(sub, "x", O_RDONLY));
    printf("\n chdir:");
    SAY("sub", fchdir(sub));
    SAY("secret", fchdir(secret));
    SAY("secret/sub", chdir(strcat(strcpy(b, "../"), "sub")));
    SAY("secret by name", chdir(n[7]));
    printf("\n");
}

static void as_user(const char *title, int secret, int sub) {
    printf("%s\n", title);
    fflush(stdout);
    pid_t p = fork();
    if (p == 0) {
        fchdir(sub);
        gid_t none = 2000;
        if (setgroups(1, &none) || setgid(1000) || setuid(1000))
            perror("user");
        look(secret, sub);
        fflush(stdout);
        _exit(0);
    }
    waitpid(p, 0, 0);
}

static int replaced(void) {
    struct stat s;
    mkdir("open", 0755);
    mkdir("shut", 0700);
    make("open/file", "x");
    make("shut/file", "x");
    if (setgid(1000) || setuid(1000))
        return perror("user"), 2;
    int through = 0;
    char whole[300];
    strcat(getcwd(whole, 256), "/open/file");
    for (int i = 0; i < 2000; i++) {
        int r = stat(whole, &s);
        if (r != 0 && errno == EACCES)
            return printf("open\nclosed\n"), 0;
        // Between the two moves nothing is there.
        if (r == 0 && ++through == 20)
            write(2, "open\n", 5);
        usleep(5000);
    }
    return printf("still open\n"), 1;
}

int main(int argc, char **argv) {
    umask(022);
    if (argc == 3 && strcmp(argv[1], "replaced") == 0)
        return chdir(argv[2]) ? 2 : replaced();
    if (argc < 2) {
        char here[256];
        struct stat s;
        printf("%s:", getcwd(here, sizeof here));
        SAY("sub", stat("sub", &s));
        printf("\n");
        return 0;
    }
    if ((mkdir(argv[1], 0755) && errno != EEXIST) || chdir(argv[1]))
        return perror("base"), 2;
    mkdir("open", 0755);
    mkdir("secret", 0700);
    mkdir("secret/sub", 0755);
    make("secret/file", "#!/none\n");
    make("secret/sub/x", "x");
    make("open/file", "x");
    symlink("../open/file", "secret/link");
    symlink("../secret/file", "open/in");
    int secret = open("secret", O_RDONLY | O_DIRECTORY), sub = open("secret/sub", O_RDONLY | O_DIRECTORY);
    as_user("closed", secret, sub);
    chmod("secret", 0711);
    as_user("others may", secret, sub);
    chmod("secret", 0700);
    as_user("closed again", secret, sub);
    chown("secret", 0, 1000);
    chmod("secret", 0710);
    struct stat s;
    printf("group: ");
    fflush(stdout);
    if (fork() == 0) {
        setgid(1000);
        setuid(1000);
        SAY("stat", stat("secret/file", &s));
        printf("\n");
        fflush(stdout);
        _exit(0);
    }
    wait(0);
    return 0;
}
