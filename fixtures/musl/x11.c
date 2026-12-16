// An X11 program with no libraries: it speaks the protocol itself, draws with the core
// requests, MIT-SHM and RENDER, reads the pixels back and reports what happens.
// `x11 [draw | shape | fixes | randr | copy TEXT [IMAGE] | paste [TARGET] | drop [TARGET] | drag TEXT | dragout URI | bench FRAMES]`.
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define W 200
#define H 100

static int sock;
static uint32_t id_base, next_resource, root, visual;
static uint16_t sequence;

static void die(const char *why) {
    printf("x11: %s\n", why);
    exit(1);
}

static void all_write(const void *data, size_t n) {
    const char *p = data;
    while (n) {
        ssize_t k = write(sock, p, n);
        if (k <= 0) die("write");
        p += k, n -= (size_t)k;
    }
}

static void all_read(void *data, size_t n) {
    char *p = data;
    while (n) {
        ssize_t k = read(sock, p, n);
        if (k <= 0) die("read");
        p += k, n -= (size_t)k;
    }
}

// One request: its words after the header, and bytes that follow them.
static void request(int major, int minor, const uint32_t *words, int n, const void *tail,
                    size_t length) {
    static const char zeros[4];
    size_t padded = (length + 3) & ~(size_t)3;
    uint32_t header = (uint32_t)major | (uint32_t)minor << 8 |
                      (uint32_t)(1 + n + padded / 4) << 16;
    all_write(&header, 4);
    all_write(words, (size_t)n * 4);
    if (length) {
        all_write(tail, length);
        all_write(zeros, padded - length);
    }
    sequence++;
}

#define REQ(major, minor, ...)                                                 \
    do {                                                                       \
        uint32_t a_[] = {__VA_ARGS__};                                         \
        request(major, minor, a_, (int)(sizeof a_ / 4), NULL, 0);              \
    } while (0)

// Events read while a reply was awaited.
static uint8_t events[256][32];
static int queued;

static uint8_t *extra;

// The next message: 0 an error, 1 a reply (its tail in `extra`), else an event.
static int message(uint8_t *m) {
    all_read(m, 32);
    // A reply and a generic event have a tail.
    if (m[0] == 1 || m[0] == 35) {
        uint32_t units;
        memcpy(&units, m + 4, 4);
        free(extra);
        extra = malloc(units * 4 + 1);
        all_read(extra, units * 4);
    }
    return m[0] & 0x7f;
}

static void keep(const uint8_t *m) {
    if (queued == 256) die("too many events");
    memcpy(events[queued++], m, 32);
}

// The reply to the last request.
static void reply(uint8_t *m) {
    for (;;) {
        int kind = message(m);
        if (kind == 1) return;
        if (kind == 0) {
            printf("x11: error %d for request %d.%d\n", m[1], m[10], m[8]);
            exit(1);
        }
        keep(m);
    }
}

static void event(int wanted, uint8_t *m) {
    for (int i = 0; i < queued; i++) {
        if ((events[i][0] & 0x7f) == wanted) {
            memcpy(m, events[i], 32);
            memmove(events[i], events[i + 1], (size_t)(--queued - i) * 32);
            return;
        }
    }
    for (;;) {
        int kind = message(m);
        if (kind == wanted) return;
        if (kind == 0) {
            printf("x11: error %d for request %d.%d\n", m[1], m[10], m[8]);
            exit(1);
        }
        keep(m);
    }
}

static uint32_t at32(const uint8_t *p) {
    uint32_t v;
    memcpy(&v, p, 4);
    return v;
}

static uint32_t new_id(void) { return id_base | ++next_resource; }

static uint32_t atom(const char *name) {
    uint8_t m[32];
    uint32_t n = (uint32_t)strlen(name);
    request(16, 0, &n, 1, name, n);
    reply(m);
    return at32(m + 8);
}

static int extension(const char *name, int *first_event) {
    uint8_t m[32];
    uint32_t n = (uint32_t)strlen(name);
    request(98, 0, &n, 1, name, n);
    reply(m);
    if (!m[8]) die(name);
    if (first_event) *first_event = m[10];
    return m[9];
}

static void connect_display(void) {
    const char *display = getenv("DISPLAY");
    if (!display || strcmp(display, ":0")) die("no DISPLAY");
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    strcpy(a.sun_path, "/tmp/.X11-unix/X0");
    sock = socket(AF_UNIX, SOCK_STREAM, 0);
    if (connect(sock, (struct sockaddr *)&a, sizeof a)) die("connect");
    uint8_t hello[12] = {'l', 0, 11, 0};
    all_write(hello, sizeof hello);
    uint8_t head[8];
    all_read(head, 8);
    if (head[0] != 1) die("refused");
    uint16_t units;
    memcpy(&units, head + 6, 2);
    uint8_t *s = malloc(units * 4);
    all_read(s, units * 4);
    id_base = at32(s + 4);
    uint16_t vendor;
    memcpy(&vendor, s + 16, 2);
    int formats = s[21];
    uint8_t *screen = s + 32 + ((vendor + 3) & ~3) + formats * 8;
    root = at32(screen);
    visual = at32(screen + 32);
    free(s);
}

// The window takes drops, said before it is mapped.
static int aware;

static uint32_t window(const char *title) {
    uint32_t w = new_id();
    // Exposure, StructureNotify, FocusChange, PropertyChange; white background.
    uint32_t create[] = {w, root, 0, W | H << 16, 0 | 1 << 16, visual, 1 << 1 | 1 << 11,
                         0xffffff, 1 << 15 | 1 << 17 | 1 << 21 | 1 << 22};
    request(1, 24, create, 9, NULL, 0);
    uint32_t name[] = {w, 39 /* WM_NAME */, 31 /* STRING */, 8, (uint32_t)strlen(title)};
    request(18, 0, name, 5, title, strlen(title));
    if (aware) {
        uint32_t version = 5, change[] = {w, atom("XdndAware"), 4 /* ATOM */, 32, 1};
        request(18, 0, change, 5, &version, 4);
    }
    REQ(8, 0, w);
    uint8_t m[32];
    event(12 /* Expose */, m);
    return w;
}

// The pixels of an area of a drawable.
static const uint32_t *pixels(uint32_t drawable, int x, int y, int w, int h) {
    uint8_t m[32];
    REQ(73, 2, drawable, (uint32_t)x | (uint32_t)y << 16, (uint32_t)w | (uint32_t)h << 16,
        0xffffffff);
    reply(m);
    return (const uint32_t *)extra;
}

static uint32_t pixel(uint32_t drawable, int x, int y) {
    return pixels(drawable, x, y, 1, 1)[0] & 0xffffff;
}

static void draw(void) {
    uint8_t m[32];
    uint32_t w = window("x11 draw");
    printf("mapped %d\n", W);

    uint32_t gc = new_id();
    REQ(55, 0, gc, w, 1 << 2 | 1 << 3, 0x0000ff, 0x00ff00);
    REQ(70, 0, w, gc, 10 | 10 << 16, 20 | 20 << 16);
    printf("fill %06x %06x\n", pixel(w, 15, 15), pixel(w, 5, 5));

    // Text with the core fonts: some pixels of the cell are of the foreground.
    uint32_t font = new_id();
    uint32_t open[] = {font, 5};
    request(45, 0, open, 2, "fixed", 5);
    REQ(56, 0, gc, 1 << 14, font);
    uint32_t text[] = {w, gc, 40 | 30 << 16};
    request(76 /* ImageText8 */, 4, text, 3, "Elfo", 4);
    const uint32_t *p = pixels(w, 40, 20, 28, 12);
    int ink = 0;
    for (int i = 0; i < 28 * 12; i++) ink += (p[i] & 0xffffff) != 0x00ff00;
    printf("text %d\n", ink > 20);

    // MIT-SHM: an image the server reads from our memory.
    int completion;
    int shm = extension("MIT-SHM", &completion);
    int id = shmget(IPC_PRIVATE, W * H * 4, IPC_CREAT | 0600);
    uint32_t *image = shmat(id, NULL, 0);
    if (id < 0 || image == (void *)-1) die("shmget");
    for (int i = 0; i < W * H; i++) image[i] = 0x123456;
    uint32_t seg = new_id();
    REQ(shm, 1, seg, (uint32_t)id, 0);
    REQ(shm, 3, w, gc, W | H << 16, 0, 50 | 50 << 16, 100 | 50 << 16, 24 | 2 << 8 | 1 << 16,
        seg, 0);
    event(completion, m);
    printf("shm %06x %06x\n", pixel(w, 100, 50), pixel(w, 99, 50));

    // RENDER: half transparent red over what is there, and a glyph through a solid fill.
    int render = extension("RENDER", NULL);
    REQ(render, 0, 0, 11);
    reply(m);
    uint32_t picture = new_id();
    REQ(render, 4, picture, w, 0x31 /* RGB24 */, 0);
    REQ(render, 26, 3 /* Over */, picture, 0x00008000, 0x80008000, 100 | 50 << 16,
        10 | 10 << 16);
    printf("render %06x\n", pixel(w, 105, 55));

    uint32_t set = new_id(), white = new_id();
    REQ(render, 17, set, 0x32 /* A8 */);
    // One glyph, 'A': 4 x 4 of full coverage.
    uint8_t glyph[4 * 4];
    memset(glyph, 0xff, sizeof glyph);
    uint32_t add[] = {set, 1, 'A', 4 | 4 << 16, 0, 4};
    request(render, 20, add, 6, glyph, sizeof glyph);
    REQ(render, 33, white, 0xffffffff, 0xffffffff);
    uint8_t string[12] = {1, 0, 0, 0, 0, 0, 0, 0, 'A'};
    int16_t at[2] = {120, 60};
    memcpy(string + 4, at, 4);
    uint32_t composite[] = {3, white, picture, 0, set, 0};
    request(render, 23, composite, 6, string, sizeof string);
    printf("glyph %06x %06x\n", pixel(w, 121, 61), pixel(w, 125, 61));

    // A triangle with antialiased edges.
    uint32_t black = new_id();
    REQ(render, 33, black, 0, 0xffff0000);
    REQ(render, 11, 3, black, picture, 0, 0, 160u << 16, 10u << 16, 190u << 16, 10u << 16,
        160u << 16, 40u << 16);
    uint32_t edge = pixel(w, 174, 25);
    printf("triangle %06x %d\n", pixel(w, 162, 12), edge != 0 && edge != pixel(w, 185, 35));

    // The keys of the mapping: evdev 30 is a letter on a Latin layout.
    REQ(101, 0, 38 | 1 << 8);
    reply(m);
    printf("key %d %d\n", m[1], at32(extra) - at32(extra + 4) == 0x20);
}

// SHAPE: a child window cut by rectangles and by a bitmap shows its parent where it is not.
static void shape(void) {
    uint8_t m[32];
    int notify;
    int major = extension("SHAPE", &notify);
    uint32_t w = window("x11 shape");
    uint32_t child = new_id();
    // 40 x 40 at 10,10, black.
    uint32_t create[] = {child, w, 10 | 10 << 16, 40 | 40 << 16, 0 | 1 << 16, visual, 1 << 1, 0};
    request(1, 24, create, 8, NULL, 0);
    REQ(8, 0, child);
    REQ(major, 6, child, 1);
    // Set the bounding shape to two squares of 10.
    uint32_t set[] = {0, child, 0, 0 | 0, 10 | 10 << 16, 20 | 20 << 16, 10 | 10 << 16};
    request(major, 1, set, 7, NULL, 0);
    event(notify, m);
    printf("notify %d %d %d %d %d\n", at32(m + 4) == child, m[1], m[8] | m[9] << 8,
           m[12] | m[13] << 8, m[20]);
    printf("cut %06x %06x %06x\n", pixel(w, 15, 15), pixel(w, 25, 25), pixel(w, 35, 35));
    REQ(major, 5, child);
    reply(m);
    printf("extents %d %d %d %d\n", m[8], m[9], m[16], m[18]);
    // Take one square away with a subtraction, then ask what is left.
    uint32_t cut[] = {3, child, 0, 0 | 0, 10 | 10 << 16};
    request(major, 1, cut, 5, NULL, 0);
    REQ(major, 8, child, 0);
    reply(m);
    printf("left %u %d %d %d\n", at32(m + 8), extra[0], extra[2], extra[4]);
    // A bitmap: only its set pixels stay.
    uint32_t bitmap = new_id(), gc = new_id();
    REQ(53, 1, bitmap, w, 40 | 40 << 16);
    REQ(55, 0, gc, bitmap, 1 << 2, 0);
    REQ(70, 0, bitmap, gc, 0, 40 | 40 << 16);
    REQ(56, 0, gc, 1 << 2, 1);
    REQ(70, 0, bitmap, gc, 0, 40 | 20 << 16);
    REQ(major, 2, 0, child, 0, bitmap);
    printf("mask %06x %06x\n", pixel(w, 45, 15), pixel(w, 45, 45));
    // The window itself, and where it takes the pointer.
    uint32_t round[] = {0, w, 0, 0, 100 | 50 << 16};
    request(major, 1, round, 5, NULL, 0);
    uint32_t input[] = {0 | 2 << 8, w, 0};
    request(major, 1, input, 3, NULL, 0);
    REQ(major, 8, w, 2);
    reply(m);
    printf("input %u\n", at32(m + 8));
    // No mask: the whole window again.
    REQ(major, 2, 0, child, 0, 0);
    printf("whole %06x\n", pixel(w, 45, 45));
}

// GLX: the version, the configurations and the size of a window.
static void glx(void) {
    uint8_t m[32];
    int major = extension("GLX", NULL);
    REQ(major, 7, 1, 4);
    reply(m);
    printf("glx %u.%u\n", at32(m + 8), at32(m + 12));
    REQ(major, 21, 0);
    reply(m);
    uint32_t configs = at32(m + 8), pairs = at32(m + 12);
    printf("configs %u %u\n", configs, at32(m + 4) == configs * pairs * 2);
    uint32_t w = window("x11 glx"), id = new_id();
    REQ(major, 31, 0, 0x100, w, id, 0);
    REQ(major, 29, id);
    reply(m);
    uint32_t width, height;
    memcpy(&width, extra + 4, 4);
    memcpy(&height, extra + 12, 4);
    printf("drawable %u %d\n", at32(m + 8), width > 0 && height > 0);
}

// What a game does with the mouse: keeps it in its window and takes its movements.
static void lock(void) {
    uint8_t m[32];
    int major = extension("XInputExtension", NULL);
    REQ(major, 47, 2 | 3 << 16);
    reply(m);
    // XISelectEvents: the raw motion (17) of all master devices, on the root window.
    REQ(major, 46, 0x26, 1, 1 | 1 << 16, 1 << 17);
    uint32_t w = window("x11 lock");
    // Watched once the window shows; then confined to it, with a grab of the pointer.
    for (int held = 0; held < 2; held++) {
        if (held) REQ(26, 0, w, 0x01010000, w, 0, 0);
        if (held) reply(m);
        event(35, m);
        int32_t x, y;
        memcpy(&x, extra + 4, 4);
        memcpy(&y, extra + 12, 4);
        printf("%s %d %d\n", held ? "confined" : "raw", x, y);
    }
}

// XFIXES: regions, the notice of a new owner of a selection, and moving the pointer.
static void fixes(void) {
    uint8_t m[32];
    int notify;
    int major = extension("XFIXES", &notify);
    REQ(major, 0, 5, 0);
    reply(m);
    printf("fixes %u\n", at32(m + 8));
    uint32_t w = window("x11 fixes");
    // Two squares of 10 that overlap by a quarter, minus a corner.
    uint32_t a = new_id(), b = new_id(), c = new_id();
    REQ(major, 5, a, 0, 10 | 10 << 16);
    REQ(major, 5, b, 5 | 5 << 16, 10 | 10 << 16);
    REQ(major, 5, c, 0, 5 | 5 << 16);
    REQ(major, 13, a, b, a);
    REQ(major, 15, a, c, a);
    REQ(major, 19, a);
    reply(m);
    int area = 0;
    for (uint32_t i = 0; i < at32(m + 4) / 2; i++) {
        uint16_t size[2];
        memcpy(size, extra + i * 8 + 4, 4);
        area += size[0] * size[1];
    }
    printf("region %d %d %d %d %d\n", area, m[8], m[10], m[12], m[14]);
    REQ(major, 21, w, 0, 0, a);
    printf("shaped %06x\n", pixel(w, 0, 0));
    uint32_t selection = atom("_ELFO_TEST");
    REQ(major, 2, w, selection, 7);
    REQ(22, 0, w, selection, 0);
    event(notify, m);
    printf("owner %d %d\n", m[1], at32(m + 8) == w);
    REQ(22, 0, 0, selection, 0);
    event(notify, m);
    printf("owner %d %u\n", m[1], at32(m + 8));
    REQ(major, 29, w);
    REQ(major, 4);
    reply(m);
    printf("cursor %d\n", m[12] > 0);
    REQ(major, 30, w);
    REQ(41 /* WarpPointer */, 0, 0, w, 0, 0, 20 | 30 << 16);
    REQ(38 /* QueryPointer */, 0, w);
    reply(m);
    printf("warp %d %d\n", m[20], m[22]);
}

// RandR: the output, its mode, and a smaller screen for a while.
static void randr(void) {
    uint8_t m[32];
    int notify;
    int major = extension("RANDR", &notify);
    uint32_t root;
    REQ(major, 0, 1, 6);
    reply(m);
    printf("randr %u.%u\n", at32(m + 8), at32(m + 12));
    REQ(14 /* GetGeometry */, 0, 0x26);
    reply(m);
    root = 0x26;
    uint16_t width = m[16] | m[17] << 8, height = m[18] | m[19] << 8;
    REQ(major, 25, root);
    reply(m);
    int modes = m[20];
    uint32_t crtc, output;
    memcpy(&crtc, extra, 4);
    memcpy(&output, extra + 4, 4);
    printf("resources %d %d %d\n", m[16], m[18], modes > 0);
    REQ(major, 9, output, 0);
    reply(m);
    // Past the 32 bytes read: the clones and name lengths, the CRTCs, modes, clones, name.
    uint16_t length;
    memcpy(&length, extra + 2, 2);
    printf("output %d %.*s\n", m[24], length, extra + 4 + 4 * (m[26] + m[28] + extra[0]));
    REQ(major, 20, crtc, 0);
    reply(m);
    printf("crtc %d\n", (m[16] | m[17] << 8) == width && (m[18] | m[19] << 8) == height);
    REQ(major, 4, root, 1);
    REQ(major, 7, root, 800 | 600 << 16, 200, 150);
    event(notify, m);
    printf("changed %d %d\n", m[24] | m[25] << 8, m[26] | m[27] << 8);
    REQ(14, 0, root);
    reply(m);
    printf("geometry %d %d\n", m[16] | m[17] << 8, m[18] | m[19] << 8);
    REQ(major, 7, root, width | height << 16, 200, 150);
    event(notify, m);
}

// Puts `text`, and `image` as image/png, in the clipboard as programs do: owns CLIPBOARD, lists
// what it has and answers for each.
static void copy(const char *text, const char *image) {
    uint8_t m[32];
    uint32_t w = window("x11 copy");
    event(9 /* FocusIn */, m);
    uint32_t clipboard = atom("CLIPBOARD"), targets = atom("TARGETS"),
             utf8 = atom("UTF8_STRING"), png = atom("image/png");
    REQ(22, 0, w, clipboard, 0);
    for (int left = image ? 3 : 2; left; left--) {
        event(30 /* SelectionRequest */, m);
        uint32_t requestor = at32(m + 12), selection = at32(m + 16), target = at32(m + 20),
                 property = at32(m + 24);
        if (target == targets) {
            uint32_t list[] = {utf8, png};
            uint32_t n = image ? 2 : 1;
            uint32_t change[] = {requestor, property, 4 /* ATOM */, 32, n};
            request(18, 0, change, 5, list, 4 * n);
        } else {
            const char *data = target == png ? image : text;
            uint32_t change[] = {requestor, property, target, 8, (uint32_t)strlen(data)};
            request(18, 0, change, 5, data, strlen(data));
        }
        uint32_t send[11] = {requestor, 0, 31, 0, requestor, selection, target, property};
        request(25, 0, send, 10, NULL, 0);
    }
    // Answered once the server has taken the last.
    REQ(43, 0);
    reply(m);
    REQ(43, 0);
    reply(m);
    printf("copied 0\n");
}

// Sends `frames` images of 1280 x 720 through MIT-SHM, one after the other is done, and tells
// how many a second.
static void bench(int frames) {
    enum { BW = 1280, BH = 720 };
    uint8_t m[32];
    uint32_t w = window("x11 bench");
    uint32_t size[] = {w, 1 << 2 | 1 << 3, BW, BH};
    request(12, 0, size, 4, NULL, 0);
    uint32_t gc = new_id();
    REQ(55, 0, gc, w, 0);
    int completion;
    int shm = extension("MIT-SHM", &completion);
    int id = shmget(IPC_PRIVATE, BW * BH * 4, IPC_CREAT | 0600);
    uint32_t *image = shmat(id, NULL, 0);
    if (id < 0 || image == (void *)-1) die("shmget");
    uint32_t seg = new_id();
    REQ(shm, 1, seg, (uint32_t)id, 0);
    struct timespec from, to;
    clock_gettime(CLOCK_MONOTONIC, &from);
    for (int f = 0; f < frames; f++) {
        image[f % (BW * BH)] = (uint32_t)f;
        REQ(shm, 3, w, gc, BW | BH << 16, 0, BW | BH << 16, 0, 24 | 2 << 8 | 1 << 16, seg, 0);
        event(completion, m);
    }
    clock_gettime(CLOCK_MONOTONIC, &to);
    double s = (to.tv_sec - from.tv_sec) + (to.tv_nsec - from.tv_nsec) / 1e9;
    printf("bench %d frames, %.0f per second\n", frames, frames / s);
}

static void paste(const char *kind) {
    uint8_t m[32];
    uint32_t w = window("x11 paste");
    event(9, m);
    uint32_t clipboard = atom("CLIPBOARD"), utf8 = atom(kind), to = atom("PASTE");
    REQ(24, 0, w, clipboard, utf8, to, 0);
    event(31 /* SelectionNotify */, m);
    if (!at32(m + 20)) {
        printf("pasted no %s\n", kind);
        return;
    }
    REQ(20, 0, w, to, 0, 0, 1000);
    reply(m);
    printf("pasted [%.*s]\n", (int)at32(m + 16), (const char *)extra);
}

// Takes what is dropped on the window: accepts the drag, asks for `kind` and prints it.
static void take_drop(const char *kind) {
    uint8_t m[32];
    aware = 1;
    uint32_t w = window("x11 drop");
    uint32_t position = atom("XdndPosition"), drop = atom("XdndDrop"),
             selection = atom("XdndSelection"), status = atom("XdndStatus"),
             finished = atom("XdndFinished"), wanted = atom(kind), to = atom("DROP");
    uint32_t source;
    do event(33 /* ClientMessage */, m);
    while (at32(m + 8) != position);
    source = at32(m + 12);
    uint32_t accept[10] = {source, 0};
    uint32_t message_[8] = {33 | 32 << 8, source, status, w, 1, 0, 0, atom("XdndActionCopy")};
    memcpy(accept + 2, message_, 32);
    request(25, 0, accept, 10, NULL, 0);
    do event(33, m);
    while (at32(m + 8) != drop);
    REQ(24, 0, w, selection, wanted, to, 0);
    event(31 /* SelectionNotify */, m);
    if (!at32(m + 20)) {
        printf("dropped no %s\n", kind);
    } else {
        REQ(20, 0, w, to, 0, 0, 1000);
        reply(m);
        int n = (int)at32(m + 16);
        while (n && (extra[n - 1] == '\n' || extra[n - 1] == '\r')) n--;
        printf("dropped [%.*s]\n", n, (const char *)extra);
    }
    uint32_t done[8] = {33 | 32 << 8, source, finished, w, 1, 0, 0, 0};
    memcpy(accept + 2, done, 32);
    request(25, 0, accept, 10, NULL, 0);
    REQ(43, 0);
    reply(m);
}

static void client_message(uint32_t to, const char *type, uint32_t d0, uint32_t d1, uint32_t d2,
                           uint32_t d3, uint32_t d4) {
    uint32_t send[10] = {to, 0};
    uint32_t message_[8] = {33 | 32 << 8, to, atom(type), d0, d1, d2, d3, d4};
    memcpy(send + 2, message_, 32);
    request(25, 0, send, 10, NULL, 0);
}

// Drags `text` to the window under the pointer that takes drops, as XDND lays out.
static void drag(const char *text) {
    uint8_t m[32];
    uint32_t w = window("x11 source");
    uint32_t selection = atom("XdndSelection"), utf8 = atom("UTF8_STRING"),
             aware = atom("XdndAware"), status = atom("XdndStatus"),
             finished = atom("XdndFinished");
    // Button release and motion, asynchronous.
    REQ(26, 0, root, 1 << 3 | 1 << 6 | 1 << 16 | 1 << 24, 0, 0, 0);
    reply(m);
    REQ(22, 0, w, selection, 0);
    uint32_t target = 0;
    int accepted = 0;
    for (;;) {
        int kind;
        if (queued) {
            memcpy(m, events[0], 32);
            memmove(events[0], events[1], (size_t)--queued * 32);
            kind = m[0] & 0x7f;
        } else {
            kind = message(m);
        }
        if (kind == 0) die("error");
        if (kind == 6 && !target) {
            REQ(38, 0, root);
            reply(m);
            uint32_t child = at32(m + 12), place = at32(m + 16);
            if (!child) continue;
            REQ(20, 0, child, aware, 0, 0, 1);
            reply(m);
            if (!at32(m + 16)) continue;
            target = child;
            client_message(target, "XdndEnter", w, 5u << 24, utf8, 0, 0);
            client_message(target, "XdndPosition", w, 0, place << 16 | place >> 16, 0,
                           atom("XdndActionCopy"));
        }
        if (kind == 33 && at32(m + 8) == status && (at32(m + 16) & 1)) accepted = 1;
        if (kind == 5) {
            REQ(27, 0, 0);
            if (!accepted) {
                printf("refused\n");
                client_message(target, "XdndLeave", w, 0, 0, 0, 0);
                break;
            }
            printf("accepted\n");
            client_message(target, "XdndDrop", w, 0, 0, 0, 0);
        }
        if (kind == 30) {
            uint32_t requestor = at32(m + 12), sel = at32(m + 16), wanted = at32(m + 20),
                     property = at32(m + 24);
            uint32_t change[] = {requestor, property, wanted, 8, (uint32_t)strlen(text)};
            request(18, 0, change, 5, text, strlen(text));
            uint32_t send[10] = {requestor, 0};
            uint32_t notify[8] = {31, 0, requestor, sel, wanted, property};
            memcpy(send + 2, notify, 32);
            request(25, 0, send, 10, NULL, 0);
        }
        if (kind == 33 && at32(m + 8) == finished) {
            printf("finished\n");
            break;
        }
    }
    REQ(43, 0);
    reply(m);
}

// Drags `uri` out of the windows: owns XdndSelection, as a drag does, and gives the address.
static void drag_out(const char *uri) {
    uint8_t m[32];
    uint32_t w = window("x11 drag");
    REQ(22, 0, w, atom("XdndSelection"), 0);
    event(30 /* SelectionRequest */, m);
    uint32_t requestor = at32(m + 12), selection = at32(m + 16), target = at32(m + 20),
             property = at32(m + 24);
    uint32_t change[] = {requestor, property, target, 8, (uint32_t)strlen(uri)};
    request(18, 0, change, 5, uri, strlen(uri));
    uint32_t send[10] = {requestor, 0};
    uint32_t notify[8] = {31, 0, requestor, selection, target, property};
    memcpy(send + 2, notify, 32);
    request(25, 0, send, 10, NULL, 0);
    REQ(43, 0);
    reply(m);
    // Time for the files to be read.
    sleep(1);
    printf("dragged out\n");
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    connect_display();
    if (argc > 2 && !strcmp(argv[1], "copy"))
        copy(argv[2], argc > 3 ? argv[3] : NULL);
    else if (argc > 1 && !strcmp(argv[1], "drop"))
        take_drop(argc > 2 ? argv[2] : "text/uri-list");
    else if (argc > 2 && !strcmp(argv[1], "drag"))
        drag(argv[2]);
    else if (argc > 2 && !strcmp(argv[1], "dragout"))
        drag_out(argv[2]);
    else if (argc > 1 && !strcmp(argv[1], "paste"))
        paste(argc > 2 ? argv[2] : "UTF8_STRING");
    else if (argc > 2 && !strcmp(argv[1], "bench"))
        bench(atoi(argv[2]));
    else if (argc > 1 && !strcmp(argv[1], "shape"))
        shape();
    else if (argc > 1 && !strcmp(argv[1], "fixes"))
        fixes();
    else if (argc > 1 && !strcmp(argv[1], "glx"))
        glx();
    else if (argc > 1 && !strcmp(argv[1], "lock"))
        lock();
    else if (argc > 1 && !strcmp(argv[1], "randr"))
        randr();
    else
        draw();
    return 0;
}
