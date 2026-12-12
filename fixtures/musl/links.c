// Symbolic links on disk: native (relative, existing, inside the root) and LX (the rest).
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include <sys/stat.h>

static void rl(const char *p) {
    char b[256];
    ssize_t n = readlink(p, b, sizeof b - 1);
    if (n < 0) { printf("%s=error %d\n", p, errno); return; }
    b[n] = 0;
    struct stat st;
    lstat(p, &st);
    printf("%s=%s lnk=%d size=%ld\n", p, b, S_ISLNK(st.st_mode) ? 1 : 0, (long)st.st_size);
}

static void rd(const char *p) {
    char b[64] = {0};
    int fd = open(p, O_RDONLY);
    if (fd < 0) { printf("read %s=error %d\n", p, errno); return; }
    ssize_t n = read(fd, b, sizeof b - 1);
    close(fd);
    printf("read %s=%.*s\n", p, (int)(n > 0 ? n : 0), b);
}

int main(void) {
    int fd = open("target.txt", O_WRONLY | O_CREAT, 0644);
    write(fd, "contents", 8);
    close(fd);
    mkdir("sub", 0755);
    fd = open("sub/inside.txt", O_WRONLY | O_CREAT, 0644);
    write(fd, "dir", 3);
    close(fd);
    fd = open("a:b", O_WRONLY | O_CREAT, 0644);
    write(fd, "colon-chars", 11);
    close(fd);

    printf("s1=%d\n", symlink("target.txt", "l1"));          // native (file)
    printf("s2=%d\n", symlink("sub", "ld"));                 // native (directory)
    printf("s3=%d\n", symlink("../target.txt", "sub/up"));   // native, goes up one level
    printf("s4=%d\n", symlink("not-exists", "l2"));          // LX: nonexistent target
    printf("s5=%d\n", symlink("/etc/passwd", "l3"));         // LX: absolute
    printf("s6=%d\n", symlink("..", "esc"));                 // LX: leaves the root (the limit is the guest's root)
    printf("s7=%d\n", symlink("a:b", "lc"));                 // native, with a translated character
    printf("s8=%d\n", symlink("./target.txt", "lp"));       // native, text with "./"
    printf("s9=%d\n", symlink("sub//inside.txt", "ldup"));   // native, text preserved with "//"
    const char *all[] = {"l1", "ld", "sub/up", "l2", "l3", "esc", "lc", "lp", "ldup"};
    for (int i = 0; i < 9; i++) rl(all[i]);
    rd("l1");
    rd("ld/inside.txt");
    rd("sub/up");
    rd("lc");
    rd("lp");
    rd("ldup");
    printf("dup=%d errno=%d\n", symlink("target.txt", "l1"), errno);
    // unlink of the link to a directory and of the link to a file; the target stays.
    printf("u1=%d u2=%d\n", unlink("ld"), unlink("l1"));
    rl("l1");
    printf("rename=%d\n", rename("lp", "lp2"));
    rl("lp2");
    rd("lp2");
    rd("target.txt");
    return 0;
}
