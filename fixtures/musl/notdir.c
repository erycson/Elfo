/* A regular file used as a directory: every call answers ENOTDIR, as on Linux.
 * notdir DIR...: each a directory it may write in.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/time.h>
#include <sys/types.h>
#include <unistd.h>

static const char *dir;
static int bad;

static void expect(long r, int want, const char *what, const char *path) {
    int got = r == -1 ? errno : 0;
    if (got != want) {
        printf("%s %s: %s, not %s\n", what, path, got ? strerror(got) : "success",
               want ? strerror(want) : "success");
        bad = 1;
    }
}

#define EXPECT(want, call, path) expect((call), want, #call, path)

static void under(const char *p) {
    static char file[512], other[512];
    snprintf(file, sizeof file, "%s/file", dir);
    snprintf(other, sizeof other, "%s/other", dir);
    struct stat s;
    struct statfs sf;
    char buf[64];
    char *args[] = {"x", 0};
    EXPECT(ENOTDIR, stat(p, &s), p);
    EXPECT(ENOTDIR, lstat(p, &s), p);
    EXPECT(ENOTDIR, open(p, O_RDONLY), p);
    EXPECT(ENOTDIR, open(p, O_WRONLY | O_CREAT, 0644), p);
    EXPECT(ENOTDIR, open(p, O_PATH), p);
    EXPECT(ENOTDIR, mkdir(p, 0755), p);
    EXPECT(ENOTDIR, rmdir(p), p);
    EXPECT(ENOTDIR, unlink(p), p);
    EXPECT(ENOTDIR, rename(p, other), p);
    EXPECT(ENOTDIR, rename(file, p), p);
    EXPECT(ENOTDIR, link(p, other), p);
    EXPECT(ENOTDIR, link(file, p), p);
    EXPECT(ENOTDIR, symlink("t", p), p);
    EXPECT(ENOTDIR, mkfifo(p, 0644), p);
    EXPECT(ENOTDIR, access(p, F_OK), p);
    EXPECT(ENOTDIR, chdir(p), p);
    EXPECT(ENOTDIR, readlink(p, buf, sizeof buf), p);
    EXPECT(ENOTDIR, execv(p, args), p);
    EXPECT(ENOTDIR, truncate(p, 0), p);
    EXPECT(ENOTDIR, chmod(p, 0644), p);
    EXPECT(ENOTDIR, chown(p, 0, 0), p);
    EXPECT(ENOTDIR, utimes(p, 0), p);
    EXPECT(ENOTDIR, statfs(p, &sf), p);
}

int main(int c, char **v) {
    for (int i = 1; i < c; i++) {
        dir = v[i];
        static char p[512];
        snprintf(p, sizeof p, "%s/file", dir);
        int f = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0755);
        if (f < 0 || close(f)) {
            perror(p);
            return 1;
        }
        const char *tails[] = {"file/x", "file/x/y"};
        for (int k = 0; k < 2; k++) {
            snprintf(p, sizeof p, "%s/%s", dir, tails[k]);
            under(p);
        }
        /* A trailing slash, or a dot, asks for a directory. */
        struct stat s;
        const char *slashes[] = {"file/", "file/.", "file/..", "file/../file"};
        for (int k = 0; k < 4; k++) {
            snprintf(p, sizeof p, "%s/%s", dir, slashes[k]);
            EXPECT(ENOTDIR, stat(p, &s), p);
            EXPECT(ENOTDIR, open(p, O_RDONLY), p);
        }
        /* What is not there stays so. */
        snprintf(p, sizeof p, "%s/none/x", dir);
        EXPECT(ENOENT, stat(p, &s), p);
        EXPECT(ENOENT, open(p, O_RDONLY), p);
        EXPECT(ENOENT, mkdir(p, 0755), p);
    }
    puts(bad ? "notdir failed" : "notdir ok");
    return bad;
}
