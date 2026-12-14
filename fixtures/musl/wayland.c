// A Wayland program with no libraries: it speaks the protocol itself, draws in shared memory
// and reports what happens. `wayland [frames]` ends after that many frames; without the
// argument it stays until the window is closed.
#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <unistd.h>

static int sock;
static uint32_t next_id = 2;

static void die(const char *why) {
    perror(why);
    exit(1);
}

// One request: words already in wire form; `fd` >= 0 goes with it.
static void request(uint32_t object, int opcode, const uint32_t *args, int n, int fd) {
    uint32_t msg[64];
    msg[0] = object;
    msg[1] = (uint32_t)(8 + n * 4) << 16 | (uint32_t)opcode;
    memcpy(msg + 2, args, n * 4);
    struct iovec iov = {msg, 8 + n * 4};
    struct msghdr h = {0};
    h.msg_iov = &iov;
    h.msg_iovlen = 1;
    union {
        struct cmsghdr align;
        char space[CMSG_SPACE(sizeof(int))];
    } control;
    if (fd >= 0) {
        h.msg_control = control.space;
        h.msg_controllen = sizeof control.space;
        struct cmsghdr *c = CMSG_FIRSTHDR(&h);
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
        c->cmsg_len = CMSG_LEN(sizeof(int));
        memcpy(CMSG_DATA(c), &fd, sizeof(int));
    }
    if (sendmsg(sock, &h, 0) < 0) die("sendmsg");
}

#define REQ(object, opcode, ...)                                                        \
    do {                                                                                \
        uint32_t a_[] = {0, ##__VA_ARGS__};                                             \
        request(object, opcode, a_ + 1, (int)(sizeof a_ / 4) - 1, -1);                  \
    } while (0)

// wl_registry.bind: name, interface, version, new id.
static uint32_t bind_global(uint32_t registry, uint32_t name, const char *interface,
                            uint32_t version) {
    uint32_t args[32] = {0};
    uint32_t len = strlen(interface) + 1, words = (len + 3) / 4, id = next_id++;
    args[0] = name;
    args[1] = len;
    memcpy(args + 2, interface, len);
    args[2 + words] = version;
    args[3 + words] = id;
    request(registry, 0, args, 4 + words, -1);
    return id;
}

static uint32_t compositor, shm, wm_base, seat, decorations;
static uint32_t surface, xdg_surface, toplevel, buffer, callback, pointer, keyboard;
static uint32_t *pixels;
static int width, height, want_w = 640, want_h = 400, pool_fd = -1;
static size_t pool_size;
static uint32_t pool;
static int frames, limit, busy;
static int mouse_x = -100, mouse_y = -100;

static void fill(int x, int y, int w, int h, uint32_t color) {
    for (int j = y < 0 ? 0 : y; j < y + h && j < height; j++)
        for (int i = x < 0 ? 0 : x; i < x + w && i < width; i++) pixels[j * width + i] = color;
}

static void make_buffer(void) {
    if (buffer) {
        REQ(buffer, 0);
        REQ(pool, 1);
        munmap(pixels, pool_size);
        close(pool_fd);
    }
    width = want_w;
    height = want_h;
    pool_size = (size_t)width * height * 4;
    pool_fd = memfd_create("pool", MFD_CLOEXEC);
    if (pool_fd < 0 || ftruncate(pool_fd, pool_size) < 0) die("memfd");
    pixels = mmap(NULL, pool_size, PROT_READ | PROT_WRITE, MAP_SHARED, pool_fd, 0);
    if (pixels == MAP_FAILED) die("mmap");
    pool = next_id++;
    uint32_t a[] = {pool, (uint32_t)pool_size};
    request(shm, 0, a, 2, pool_fd);
    buffer = next_id++;
    REQ(pool, 0, buffer, 0, (uint32_t)width, (uint32_t)height, (uint32_t)width * 4, 1);
}

static void draw(void) {
    if (width != want_w || height != want_h) make_buffer();
    for (int y = 0; y < height; y++)
        for (int x = 0; x < width; x++)
            pixels[y * width + x] =
                0xff000000u | (uint32_t)(x * 255 / width) << 16 |
                (uint32_t)(y * 255 / height) << 8 | 0x60;
    int side = 60, run = width - side > 0 ? width - side : 1;
    int at = frames * 4 % (2 * run);
    fill(at < run ? at : 2 * run - at, height / 2 - side / 2, side, side, 0xffffffffu);
    fill(mouse_x - 5, mouse_y - 5, 11, 11, 0xff000000u);
    callback = next_id++;
    REQ(surface, 3, callback);
    REQ(surface, 1, buffer, 0, 0);
    REQ(surface, 9, 0, 0, (uint32_t)width, (uint32_t)height);
    REQ(surface, 6);
    busy = 1;
}

static void say(const char *what, int a, int b) {
    printf("%s %d %d\n", what, a, b);
    fflush(stdout);
}

static void event(uint32_t object, int op, const uint32_t *a) {
    if (object == 1 && op == 0) {
        printf("error %u %u %s\n", a[0], a[1], (const char *)(a + 3));
        exit(2);
    }
    if (object == surface || !object) return;
    if (object == wm_base && op == 0) REQ(wm_base, 3, a[0]);
    if (object == toplevel && op == 0 && a[0] && a[1]) {
        want_w = a[0];
        want_h = a[1];
        say("size", want_w, want_h);
    }
    if (object == toplevel && op == 1) {
        puts("close");
        exit(0);
    }
    if (object == xdg_surface && op == 0) {
        REQ(xdg_surface, 4, a[0]);
        if (!busy) draw();
    }
    if (object == callback && op == 0) {
        busy = 0;
        frames++;
        if (frames == 2) say("shown", width, height);
        if (limit && frames >= limit) {
            say("frames", frames, 0);
            exit(0);
        }
        draw();
    }
    if (object == pointer) {
        if (op == 0 || op == 2) {
            const uint32_t *p = a + (op == 0 ? 2 : 1);
            mouse_x = (int32_t)p[0] / 256;
            mouse_y = (int32_t)p[1] / 256;
        }
        if (op == 3) say("button", a[2], a[3]);
        if (op == 4) say("axis", a[1], (int32_t)a[2] / 256);
    }
    if (object == keyboard) {
        if (op == 0) {
            int fd = -1;
            extern int received_fd;
            fd = received_fd;
            char *map = fd < 0 ? MAP_FAILED : mmap(NULL, a[1], PROT_READ, MAP_PRIVATE, fd, 0);
            if (map == MAP_FAILED) die("keymap");
            say("keymap", a[1] > 100, strncmp(map, "xkb_keymap", 10) == 0);
        }
        if (op == 1) say("focus", 1, 0);
        if (op == 3) say("key", a[2], a[3]);
        if (op == 4) say("modifiers", a[1], a[3]);
    }
}

int received_fd = -1;

int main(int argc, char **argv) {
    limit = argc > 1 ? atoi(argv[1]) : 0;
    const char *dir = getenv("XDG_RUNTIME_DIR"), *name = getenv("WAYLAND_DISPLAY");
    if (!dir || !name) {
        fputs("no WAYLAND_DISPLAY (run with --gui)\n", stderr);
        return 1;
    }
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    snprintf(addr.sun_path, sizeof addr.sun_path, "%s/%s", dir, name);
    sock = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (connect(sock, (struct sockaddr *)&addr, sizeof addr) < 0) die("connect");

    uint32_t registry = next_id++, done = next_id++;
    REQ(1, 1, registry);
    REQ(1, 0, done);
    static unsigned char in[65536];
    size_t have = 0;
    int ready = 0;
    for (;;) {
        union {
            struct cmsghdr align;
            char space[CMSG_SPACE(4 * sizeof(int))];
        } control;
        struct iovec iov = {in + have, sizeof in - have};
        struct msghdr h = {0};
        h.msg_iov = &iov;
        h.msg_iovlen = 1;
        h.msg_control = control.space;
        h.msg_controllen = sizeof control.space;
        ssize_t n = recvmsg(sock, &h, 0);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) {
            puts("gone");
            return limit ? 1 : 0;
        }
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&h); c; c = CMSG_NXTHDR(&h, c))
            if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS)
                memcpy(&received_fd, CMSG_DATA(c), sizeof(int));
        have += n;
        size_t at = 0;
        while (have - at >= 8) {
            uint32_t msg[1024];
            uint32_t head;
            memcpy(&head, in + at + 4, 4);
            size_t size = head >> 16;
            if (size < 8 || size > sizeof msg || have - at < size) break;
            memcpy(msg, in + at, size);
            at += size;
            uint32_t object = msg[0];
            int op = head & 0xffff;
            if (object == registry && op == 0) {
                const char *interface = (const char *)(msg + 4);
                if (!strcmp(interface, "wl_compositor"))
                    compositor = bind_global(registry, msg[2], interface, 4);
                else if (!strcmp(interface, "wl_shm"))
                    shm = bind_global(registry, msg[2], interface, 1);
                else if (!strcmp(interface, "wl_seat"))
                    seat = bind_global(registry, msg[2], interface, 5);
                else if (!strcmp(interface, "xdg_wm_base"))
                    wm_base = bind_global(registry, msg[2], interface, 2);
                else if (!strcmp(interface, "zxdg_decoration_manager_v1"))
                    decorations = bind_global(registry, msg[2], interface, 1);
            } else if (object == done && op == 0 && !ready) {
                ready = 1;
                if (!compositor || !shm || !wm_base || !seat) die("globals");
                pointer = next_id++;
                keyboard = next_id++;
                REQ(seat, 0, pointer);
                REQ(seat, 1, keyboard);
                surface = next_id++;
                xdg_surface = next_id++;
                toplevel = next_id++;
                REQ(compositor, 0, surface);
                REQ(wm_base, 2, xdg_surface, surface);
                REQ(xdg_surface, 1, toplevel);
                if (decorations) {
                    uint32_t decoration = next_id++;
                    REQ(decorations, 1, decoration, toplevel);
                }
                // set_title "Elfo: Linux window"
                uint32_t title[6] = {19};
                memcpy(title + 1, "Elfo: Linux window", 19);
                request(toplevel, 2, title, 6, -1);
                REQ(surface, 6);
            } else {
                event(object, op, msg + 2);
            }
        }
        memmove(in, in + at, have - at);
        have -= at;
    }
}
