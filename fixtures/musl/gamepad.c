// Reads a game controller through evdev. With ELFO_GAMEPAD_TEST the controller is made up:
// A held, the left stick at x=1000, and the right trigger following the strong motor. It is
// plugged and unplugged by writing the mask of the controllers to /pad/mask. "sony" reads the
// made-up DualSense: its motion sensors, touchpad, LEDs and battery.
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <linux/joystick.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/inotify.h>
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

// Periodic effects follow the gain, and closing the device that uploaded one ends it.
static void forces(int watcher) {
    int count = 0;
    unsigned char ff[16] = {0};
    int fd = open("/dev/input/event0", O_RDWR);
    ioctl(fd, EVIOCGEFFECTS, &count);
    ioctl(fd, EVIOCGBIT(EV_FF, sizeof ff), ff);
    printf("ff %d %d %d %d %d\n", count, BIT(ff, FF_RUMBLE), BIT(ff, FF_PERIODIC),
           BIT(ff, FF_SINE), BIT(ff, FF_GAIN));
    struct input_event gain = {.type = EV_FF, .code = FF_GAIN, .value = 0x8000};
    struct ff_effect sine = {.type = FF_PERIODIC, .id = -1};
    sine.u.periodic.waveform = FF_SINE;
    sine.u.periodic.period = 100;
    sine.u.periodic.magnitude = 0x7fff;
    int r = ioctl(fd, EVIOCSFF, &sine);
    printf("sine %d %d\n", r, sine.id);
    struct input_event play = {.type = EV_FF, .code = sine.id, .value = 1};
    write(fd, &gain, sizeof gain);
    write(fd, &play, sizeof play);
    report(watcher);
    // Another descriptor cannot remove it.
    r = ioctl(watcher, EVIOCRMFF, (long)sine.id);
    printf("other %d %d\n", r, errno);
    close(fd);
    report(watcher);
}

// The same controller through joydev.
static void joystick(void) {
    int fd = open("/dev/input/js0", O_RDONLY | O_NONBLOCK);
    if (fd < 0) {
        printf("open js0 %d\n", errno);
        return;
    }
    struct stat s;
    fstat(fd, &s);
    unsigned version = 0;
    unsigned char axes = 0, buttons = 0;
    char name[64] = {0};
    ioctl(fd, JSIOCGVERSION, &version);
    ioctl(fd, JSIOCGAXES, &axes);
    ioctl(fd, JSIOCGBUTTONS, &buttons);
    ioctl(fd, JSIOCGNAME(sizeof name), name);
    printf("js %u:%u %x %d %d [%s]\n", major(s.st_rdev), minor(s.st_rdev), version, axes,
           buttons, name);
    unsigned char axmap[ABS_CNT];
    unsigned short btnmap[KEY_MAX - BTN_MISC + 1];
    ioctl(fd, JSIOCGAXMAP, axmap);
    ioctl(fd, JSIOCGBTNMAP, btnmap);
    printf("maps %d %d %x %x\n", axmap[0], axmap[7], btnmap[0], btnmap[10]);
    struct js_event e;
    int count = 0, held = 0, x = 0;
    while (read(fd, &e, sizeof e) == sizeof e && e.type & JS_EVENT_INIT) {
        count++;
        if (e.type == (JS_EVENT_BUTTON | JS_EVENT_INIT) && e.number == 0) held = e.value;
        if (e.type == (JS_EVENT_AXIS | JS_EVENT_INIT) && e.number == 0) x = e.value;
    }
    printf("init %d %d %d\n", count, held, x);
    struct js_corr corr[8];
    ioctl(fd, JSIOCGCORR, corr);
    printf("corr %d %d %d %d\n", corr[0].type, corr[0].coef[0], corr[0].coef[1], corr[0].coef[2]);
    close(fd);
}

// Unplugs the controller and plugs it back, watching as udev-less programs do.
static void plug(const char *mask) {
    int fd = open("/pad/mask", O_WRONLY | O_TRUNC);
    if (fd < 0 || write(fd, mask, strlen(mask)) != (ssize_t)strlen(mask)) puts("no mask");
    close(fd);
}

static void changes(int watch) {
    int seen = 0;
    while (seen < 2) {
        struct pollfd p = {watch, POLLIN, 0};
        if (poll(&p, 1, 5000) != 1) {
            puts("no change");
            return;
        }
        char buf[512];
        int n = read(watch, buf, sizeof buf);
        for (int at = 0; at < n;) {
            struct inotify_event *e = (void *)(buf + at);
            if (e->mask & (IN_CREATE | IN_DELETE)) {
                printf("%s %s\n", e->mask & IN_CREATE ? "added" : "removed", e->name);
                seen++;
            }
            at += sizeof *e + e->len;
        }
    }
}

static void hotplug(void) {
    int watch = inotify_init1(IN_CLOEXEC);
    inotify_add_watch(watch, "/dev/input", IN_CREATE | IN_DELETE | IN_ATTRIB);
    int fd = open("/dev/input/event0", O_RDONLY);
    int js = open("/dev/input/js0", O_RDONLY | O_NONBLOCK);
    struct js_event j;
    while (read(js, &j, sizeof j) == sizeof j) {
    }
    plug("0");
    changes(watch);
    struct pollfd p = {fd, POLLIN, 0};
    struct input_event e;
    int gone = 0;
    // What was queued is still read.
    while (poll(&p, 1, 5000) == 1) {
        if (read(fd, &e, sizeof e) < 0) {
            gone = errno == ENODEV;
            break;
        }
    }
    char name[8];
    int r = ioctl(fd, EVIOCGNAME(sizeof name), name);
    printf("unplugged %d %d %d\n", gone, !!(p.revents & POLLHUP), r < 0 && errno == ENODEV);
    printf("missing %d\n", open("/dev/input/js0", O_RDONLY) < 0 && errno == ENOENT);
    plug("1");
    changes(watch);
    int again = open("/dev/input/event0", O_RDONLY);
    printf("back %d %d\n", again >= 0, access("/sys/class/input/js0/dev", R_OK) == 0);
    close(again);
    close(js);
    close(fd);
    close(watch);
}

// A joystick that is not XInput, through both interfaces.
static void stick(void) {
    int fd = open("/dev/input/event0", O_RDONLY);
    char name[64] = {0};
    struct input_id id;
    ioctl(fd, EVIOCGNAME(sizeof name), name);
    ioctl(fd, EVIOCGID, &id);
    printf("name [%s] %04x:%04x\n", name, id.vendor, id.product);
    unsigned char types[4] = {0}, keys[96] = {0}, axes[8] = {0};
    ioctl(fd, EVIOCGBIT(0, sizeof types), types);
    ioctl(fd, EVIOCGBIT(EV_KEY, sizeof keys), keys);
    ioctl(fd, EVIOCGBIT(EV_ABS, sizeof axes), axes);
    printf("bits %d %d %d %d %d\n", BIT(types, EV_MSC), BIT(types, EV_FF), BIT(keys, BTN_TRIGGER),
           BIT(keys, BTN_TRIGGER_HAPPY2), BIT(axes, ABS_THROTTLE));
    struct input_absinfo abs;
    ioctl(fd, EVIOCGABS(ABS_HAT0Y), &abs);
    printf("hat %d %d %d\n", abs.value, abs.minimum, abs.maximum);
    ioctl(fd, EVIOCGABS(ABS_X), &abs);
    printf("abs %d %d %d %d %d\n", abs.value, abs.minimum, abs.maximum, abs.fuzz, abs.flat);
    int js = open("/dev/input/js0", O_RDONLY | O_NONBLOCK);
    unsigned char count = 0, buttons = 0;
    ioctl(js, JSIOCGAXES, &count);
    ioctl(js, JSIOCGBUTTONS, &buttons);
    struct js_event e;
    int first = 0, x = 0;
    while (read(js, &e, sizeof e) == sizeof e) {
        if (e.type == (JS_EVENT_BUTTON | JS_EVENT_INIT) && e.number == 0) first = e.value;
        if (e.type == (JS_EVENT_AXIS | JS_EVENT_INIT) && e.number == 0) x = e.value;
    }
    printf("js %d %d %d %d\n", count, buttons, first, x);
}

static void list(const char *path) {
    struct dirent **entries;
    int n = scandir(path, &entries, NULL, alphasort);
    printf("%s:", path);
    for (int i = 0; i < n; i++)
        if (entries[i]->d_name[0] != '.') printf(" %s", entries[i]->d_name);
    puts("");
}

static void show(const char *path) {
    char text[128] = {0};
    int fd = open(path, O_RDONLY);
    if (fd < 0 || read(fd, text, sizeof text - 1) < 0) {
        printf("%s: error %d\n", path, errno);
    } else {
        text[strcspn(text, "\n")] = 0;
        printf("%s\n", text);
    }
    close(fd);
}

static void store(const char *path, const char *text) {
    int fd = open(path, O_WRONLY | O_TRUNC);
    if (fd < 0) {
        printf("write %d\n", errno);
        return;
    }
    int n = write(fd, text, strlen(text));
    printf("write %d\n", n < 0 ? -errno : n == (int)strlen(text));
    close(fd);
}

// The timestamp of the next report of a motion sensor.
static int stamp(int fd) {
    int value = -1;
    struct input_event e;
    while (read(fd, &e, sizeof e) == sizeof e && e.type != EV_SYN)
        if (e.type == EV_MSC && e.code == MSC_TIMESTAMP) value = e.value;
    return value;
}

// The made-up DualSense, through its three devices and its files.
static void sony(void) {
    list("/dev/input");
    for (int i = 0; i < 3; i++) {
        char path[32], name[64] = {0}, uniq[32] = {0};
        unsigned char props[4] = {0};
        struct input_id id;
        sprintf(path, "/dev/input/event%d", i);
        int fd = open(path, O_RDONLY);
        ioctl(fd, EVIOCGNAME(sizeof name), name);
        ioctl(fd, EVIOCGUNIQ(sizeof uniq), uniq);
        ioctl(fd, EVIOCGPROP(sizeof props), props);
        ioctl(fd, EVIOCGID, &id);
        printf("[%s] %s %x %04x\n", name, uniq, props[0], id.version);
        close(fd);
    }

    int motion = open("/dev/input/event1", O_RDONLY);
    unsigned char msc[1] = {0};
    ioctl(motion, EVIOCGBIT(EV_MSC, sizeof msc), msc);
    struct input_absinfo y, rx;
    int first = stamp(motion), second = stamp(motion);
    ioctl(motion, EVIOCGABS(ABS_Y), &y);
    ioctl(motion, EVIOCGABS(ABS_RX), &rx);
    printf("motion %d %d %d %d %d %d\n", BIT(msc, MSC_TIMESTAMP), second - first, y.value,
           y.resolution, rx.value, rx.resolution);
    close(motion);

    int pad = open("/dev/input/event2", O_RDONLY);
    struct input_absinfo x;
    ioctl(pad, EVIOCGABS(ABS_MT_POSITION_X), &x);
    printf("surface %d\n", x.maximum);
    plug("96");
    report(pad);
    struct {
        unsigned code;
        int values[2];
    } slots = {ABS_MT_TRACKING_ID, {7, 7}};
    ioctl(pad, EVIOCGMTSLOTS(sizeof slots), &slots);
    printf("slots %d %d\n", slots.values[0], slots.values[1]);
    plug("32");
    report(pad);
    close(pad);

    list("/sys/class/leds");
    list("/sys/class/power_supply");
    const char *battery = "/sys/class/power_supply/ps-controller-battery-aa:bb:cc:dd:ee:ff";
    char path[160];
    sprintf(path, "%s/capacity", battery);
    show(path);
    sprintf(path, "%s/status", battery);
    show(path);
    show("/sys/class/input/event1/device/properties");
    show("/sys/class/input/input0/capabilities/key");
    show("/sys/class/leds/input0:white:player-3/brightness");
    show("/sys/class/leds/input0:rgb:indicator/multi_index");
    store("/sys/class/leds/input0:rgb:indicator/multi_intensity", "10 20 30\n");
    show("/sys/class/leds/input0:rgb:indicator/multi_intensity");
    store("/sys/class/leds/input0:white:player-1/brightness", "1\n");
    show("/sys/class/leds/input0:white:player-1/brightness");
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "sony")) {
        sony();
        return 0;
    }
    if (argc > 1 && !strcmp(argv[1], "stick")) {
        stick();
        return 0;
    }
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
    forces(fd);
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
    joystick();
    fflush(stdout);
    hotplug();
    return 0;
}
