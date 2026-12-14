// A pseudo-terminal end to end: master in the parent, a shell-like child on the slave.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

static char out[4096];
static size_t got;

// Reads the master until `text` shows up (or the slave is gone).
static int expect(int fd, const char *text) {
    for (;;) {
        if (strstr(out, text))
            return 1;
        struct pollfd p = {fd, POLLIN, 0};
        if (poll(&p, 1, 5000) <= 0)
            return 0;
        ssize_t n = read(fd, out + got, sizeof out - 1 - got);
        if (n <= 0)
            return 0;
        got += n;
        out[got] = 0;
    }
}

static volatile sig_atomic_t interrupted;
static void on_int(int s) {
    (void)s;
    interrupted = 1;
}

static void child(const char *name) {
    setsid();
    int s = open(name, O_RDWR);
    if (s < 0)
        _exit(10);
    dup2(s, 0);
    dup2(s, 1);
    dup2(s, 2);
    if (s > 2)
        close(s);
    struct winsize w;
    ioctl(0, TIOCGWINSZ, &w);
    int tty = open("/dev/tty", O_RDWR);
    printf("isatty=%d name=%s size=%dx%d fg=%d tty=%d\n", isatty(0), ttyname(0), w.ws_row,
           w.ws_col, tcgetpgrp(0) == getpgrp(), tty >= 0);
    fflush(stdout);
    char line[128];
    if (!fgets(line, sizeof line, stdin))
        _exit(11);
    printf("line=%s", line);
    fflush(stdout);
    signal(SIGINT, on_int);
    printf("waiting\n");
    fflush(stdout);
    while (!interrupted)
        usleep(1000);
    printf("interrupted\n");
    fflush(stdout);
    ssize_t n = read(0, line, sizeof line);
    printf("eof=%zd\n", n);
    fflush(stdout);
    _exit(0);
}

int main(void) {
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    if (m < 0 || grantpt(m) || unlockpt(m)) {
        perror("ptmx");
        return 1;
    }
    char name[64];
    snprintf(name, sizeof name, "%s", ptsname(m));
    // Through ioctl() the command arrives with its sign extended.
    unsigned number = 99;
    int asked = ioctl(m, TIOCGPTN, &number);
    printf("number=%d/%u\n", asked, number);
    struct winsize w = {33, 101, 0, 0};
    ioctl(m, TIOCSWINSZ, &w);
    struct stat st;
    printf("slave=%s chr=%d\n", name, stat(name, &st) == 0 && S_ISCHR(st.st_mode));
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        close(m);
        child(name);
    }
    int ok = expect(m, "tty=1\r\n");
    char *nl = strchr(out, '\r');
    if (nl)
        printf("%.*s\n", (int)(nl - out), out);
    // Typed with a mistake and fixed with backspace.
    write(m, "helx\x7flo\r", 8);
    ok &= expect(m, "line=hello\r\n");
    ok &= expect(m, "waiting\r\n");
    write(m, "\x03", 1);
    ok &= expect(m, "interrupted\r\n");
    write(m, "\x04", 1);
    ok &= expect(m, "eof=0\r\n");
    int status = 0;
    waitpid(pid, &status, 0);
    // The slave is gone: the master reports it.
    char c;
    ssize_t n;
    do
        n = read(m, &c, 1);
    while (n > 0);
    printf("ok=%d exit=%d eio=%d\n", ok, WEXITSTATUS(status), n < 0 && errno == EIO);
    // Packet mode, as terminal emulators read it: a status byte before the data.
    int m2 = posix_openpt(O_RDWR | O_NOCTTY), on = 1, state = 0;
    unlockpt(m2);
    int s2 = open(ptsname(m2), O_RDWR | O_NOCTTY);
    int set = ioctl(m2, TIOCPKT, &on);
    ioctl(m2, TIOCGPKT, &state);
    write(s2, "hi", 2);
    char packet[8] = {9, 9, 9};
    n = read(m2, packet, sizeof packet);
    printf("packet=%d/%d read=%zd %d%c%c slave=%d\n", set, state, n, packet[0], packet[1],
           packet[2], ioctl(s2, TIOCPKT, &on) == -1 && errno == ENOTTY);
    if (!ok)
        printf("got: %s\n", out);
    return !ok;
}
