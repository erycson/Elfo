// What the fixtures that read /proc share.
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("FAILED line %d: %s (errno %d)\n", __LINE__, #x, errno); \
    fflush(stdout); _exit(1); } } while (0)

// The contents of a file of /proc/<id>, or of /proc/<id>/task/<tid>.
static __attribute__((unused)) char *read_of(int id, int tid, const char *file) {
    static char text[8][8192];
    static int turn;
    char *out = text[turn++ % 8];
    char path[128];
    if (tid)
        snprintf(path, sizeof path, "/proc/%d/task/%d/%s", id, tid, file);
    else if (id)
        snprintf(path, sizeof path, "/proc/%d/%s", id, file);
    else
        snprintf(path, sizeof path, "/proc/self/%s", file);
    int f = open(path, O_RDONLY);
    if (f < 0) {
        printf("FAILED to open %s (errno %d)\n", path, errno);
        fflush(stdout);
        _exit(1);
    }
    ssize_t n = 0, r;
    while ((r = read(f, out + n, 8191 - n)) > 0)
        n += r;
    out[n] = 0;
    close(f);
    return out;
}

// The value of a line of status, without the newline; "-" if there is none.
static __attribute__((unused)) const char *line(const char *status, const char *name) {
    static char value[8][256];
    static int turn;
    char *out = value[turn++ % 8];
    size_t n = strlen(name);
    for (const char *at = status; at; at = strchr(at, '\n'), at = at ? at + 1 : 0)
        if (!strncmp(at, name, n) && at[n] == ':') {
            snprintf(out, 256, "%.*s", (int)strcspn(at + n + 2, "\n"), at + n + 2);
            return out;
        }
    return "-";
}

static __attribute__((unused)) long number(const char *status, const char *name) { return atol(line(status, name)); }

// Field 1 and field 2 (without the parentheses) of a stat.
static __attribute__((unused)) int stat_is(const char *stat, int id, const char *name) {
    char want[64];
    snprintf(want, sizeof want, "%d (%s) ", id, name);
    return !strncmp(stat, want, strlen(want));
}

static __attribute__((unused)) int put(int id, int tid, const char *name) {
    char path[128];
    if (tid)
        snprintf(path, sizeof path, "/proc/%d/task/%d/comm", id, tid);
    else if (id)
        snprintf(path, sizeof path, "/proc/%d/comm", id);
    else
        snprintf(path, sizeof path, "/proc/self/comm");
    int f = open(path, O_WRONLY);
    if (f < 0)
        return -1;
    int r = write(f, name, strlen(name));
    close(f);
    return r;
}
