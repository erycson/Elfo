// Reads a game controller through evdev. With ELFO_GAMEPAD_TEST the controller is made up:
// A held, the left stick at x=1000, and the right trigger following the strong motor.
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

#define BIT(bits, n) ((bits)[(n) / 8] >> ((n) % 8) & 1)

// Prints the events up to the next SYN_REPORT.
static void report(int fd) {
    for (;;) {
        struct pollfd p = {fd, POLLIN, 0};
        if (poll(&p, 1, 5000) != 1) {
            puts("no event");
            return;
        }
        struct input_event e;
        if (read(fd, &e, sizeof e) != sizeof e) {
            puts("short read");
            return;
        }
        if (e.type == EV_SYN) return;
        printf("event %d %d %d\n", e.type, e.code, e.value);
    }
}

int main(void) {
    DIR *d = opendir("/dev/input");
    if (!d) {
        printf("no devices %d\n", errno == ENOENT);
        return 0;
    }
    struct dirent *entry;
    while ((entry = readdir(d)))
        if (entry->d_name[0] != '.') printf("node %s\n", entry->d_name);
    closedir(d);

    int fd = open("/dev/input/event0", O_RDWR | O_NONBLOCK);
    if (fd < 0) return printf("open %d\n", errno), 1;
    struct stat s;
    fstat(fd, &s);
    printf("char %d %u:%u\n", S_ISCHR(s.st_mode), major(s.st_rdev), minor(s.st_rdev));
    char name[64] = {0};
    struct input_id id;
    int n = ioctl(fd, EVIOCGNAME(sizeof name), name);
    ioctl(fd, EVIOCGID, &id);
    printf("name %d [%s] %04x:%04x\n", n > 0, name, id.vendor, id.product);
    unsigned char types[4] = {0}, keys[96] = {0}, axes[8] = {0};
    ioctl(fd, EVIOCGBIT(0, sizeof types), types);
    ioctl(fd, EVIOCGBIT(EV_KEY, sizeof keys), keys);
    ioctl(fd, EVIOCGBIT(EV_ABS, sizeof axes), axes);
    printf("bits %d %d %d %d %d\n", BIT(types, EV_KEY), BIT(types, EV_FF), BIT(keys, BTN_SOUTH),
           BIT(keys, BTN_LEFT), BIT(axes, ABS_HAT0Y));
    struct input_absinfo abs;
    ioctl(fd, EVIOCGABS(ABS_X), &abs);
    printf("abs %d %d %d\n", abs.value, abs.minimum, abs.maximum);
    memset(keys, 0, sizeof keys);
    ioctl(fd, EVIOCGKEY(sizeof keys), keys);
    printf("held %d\n", BIT(keys, BTN_SOUTH));
    report(fd);

    struct ff_effect effect = {0};
    effect.type = FF_RUMBLE;
    effect.id = -1;
    effect.u.rumble.strong_magnitude = 0x8000;
    effect.replay.length = 100;
    int r = ioctl(fd, EVIOCSFF, &effect);
    printf("effect %d %d\n", r, effect.id);
    struct input_event play = {.type = EV_FF, .code = effect.id, .value = 1};
    printf("play %d\n", (int)write(fd, &play, sizeof play));
    // The motor turns on, and off when the effect is over.
    report(fd);
    report(fd);
    printf("remove %d\n", ioctl(fd, EVIOCRMFF, (long)effect.id));
    // Nothing more, and a read does not wait.
    struct input_event e;
    int got = read(fd, &e, sizeof e);
    printf("empty %d\n", got < 0 && errno == EAGAIN);
    fflush(stdout);
    // A child of a fork opens its own.
    if (fork() == 0) {
        int other = open("/dev/input/event0", O_RDONLY);
        report(other);
        fflush(stdout);
        _exit(0);
    }
    wait(NULL);
    close(fd);
    return 0;
}
