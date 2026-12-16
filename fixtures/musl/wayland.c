// A Wayland program with no libraries: it speaks the protocol itself, draws in shared memory
// and reports what happens. `wayland [frames [copy TEXT [IMAGE] | paste [TYPE] | drop [TYPE] | take [TYPE] | drag TEXT]]` ends after that many frames;
// without the argument it stays until the window is closed. `copy` puts TEXT in the clipboard,
// `paste` prints what is there.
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
static uint32_t data_manager, data_device, data_source, data_offer;
static int dropping;
// The mouse held as a game holds it.
static int locking;
// Shown through a viewport, and the screen asked about.
static int viewing;
static uint32_t output, viewporter, viewport, outputs, xdg_output;
static uint32_t relative_manager, constraints, relative, lock;
// What is dragged from the window to itself.
static const char *drag_text;
static uint32_t drag_offer, drag_serial;
static int drag_read = -1;
static int taking;
static uint32_t leaving;
static const char *copy_text, *copy_image, *paste_type = "text/plain;charset=utf-8";
static int paste, pasted;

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

// A request with one string, after the words given.
static void string_request(uint32_t object, int opcode, const char *s, int fd) {
    uint32_t args[32] = {0};
    uint32_t len = strlen(s) + 1;
    args[0] = len;
    memcpy(args + 1, s, len);
    request(object, opcode, args, 1 + (len + 3) / 4, fd);
}

// A 24x24 square with its hot spot in the middle, as the cursor.
static void set_cursor(uint32_t serial) {
    int side = 24, size = side * side * 4;
    int fd = memfd_create("cursor", MFD_CLOEXEC);
    if (fd < 0 || ftruncate(fd, size) < 0) die("memfd");
    uint32_t *p = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (p == MAP_FAILED) die("mmap");
    for (int i = 0; i < side * side; i++) p[i] = 0xc0c04020u;
    uint32_t cursor_pool = next_id++, cursor_buffer = next_id++, cursor = next_id++;
    uint32_t a[] = {cursor_pool, (uint32_t)size};
    request(shm, 0, a, 2, fd);
    REQ(cursor_pool, 0, cursor_buffer, 0, (uint32_t)side, (uint32_t)side, (uint32_t)side * 4, 0);
    REQ(compositor, 0, cursor);
    REQ(cursor, 1, cursor_buffer, 0, 0);
    REQ(cursor, 6);
    REQ(pointer, 0, serial, cursor, (uint32_t)side / 2, (uint32_t)side / 2);
    munmap(p, size);
    close(fd);
}

// The descriptors received, in the order of the events they go with.
static int fds[16], fd_in, fd_out;

static int next_fd(void) {
    return fd_out < fd_in ? fds[fd_out++ % 16] : -1;
}

static void paste_now(void) {
    int ends[2];
    if (pipe(ends) < 0) die("pipe");
    string_request(data_offer, 1, paste_type, ends[1]);
    close(ends[1]);
    char text[256] = {0};
    size_t have = 0;
    ssize_t n;
    while (have < sizeof text - 1 && (n = read(ends[0], text + have, sizeof text - 1 - have)) > 0)
        have += n;
    close(ends[0]);
    printf("pasted [%s]\n", text);
    fflush(stdout);
}

// Reads what was dropped and prints it, without the line end.
static void drop_now(void) {
    int ends[2];
    if (pipe(ends) < 0) die("pipe");
    string_request(data_offer, 1, paste_type, ends[1]);
    close(ends[1]);
    char text[1024] = {0};
    size_t have = 0;
    ssize_t n;
    while (have < sizeof text - 1 && (n = read(ends[0], text + have, sizeof text - 1 - have)) > 0)
        have += n;
    close(ends[0]);
    while (have && (text[have - 1] == '\n' || text[have - 1] == '\r')) text[--have] = 0;
    printf("dropped [%s]\n", text);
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
    if (object == data_device && op == 0) data_offer = a[0];
    if (drag_text) {
        if (object == data_device && op == 1) {
            say("drag enter", a[4] != 0, 0);
            drag_offer = a[4];
            uint32_t accept[32] = {a[0], 11};
            memcpy(accept + 2, "text/plain", 11);
            request(drag_offer, 0, accept, 5, -1);
            REQ(drag_offer, 4, 3, 2);
        }
        if (object == data_device && op == 4 && drag_offer) {
            int ends[2];
            if (pipe(ends) < 0) die("pipe");
            string_request(drag_offer, 1, "text/plain", ends[1]);
            close(ends[1]);
            drag_read = ends[0];
        }
        if (object == data_source && op == 5) say("action", a[0], 0);
        if (object == data_source && op == 2) {
            say("cancelled", 0, 0);
            exit(1);
        }
        if (object == data_source && op == 3) say("performed", 0, 0);
        if (object == data_source && op == 4) {
            say("finished", 0, 0);
            exit(0);
        }
        if (object == data_source && op == 1) {
            int to = next_fd();
            if (write(to, drag_text, strlen(drag_text)) < 0) die("write");
            close(to);
            char text[256] = {0};
            // With nothing to read, the drag left the windows: Windows reads it.
            if (drag_read < 0) return;
            if (read(drag_read, text, sizeof text - 1) < 0) die("read");
            close(drag_read);
            printf("dragged [%s]\n", text);
            fflush(stdout);
            REQ(drag_offer, 3);
        }
        if (object == data_source) return;
        if (object == pointer && op == 0 && !data_source) {
            drag_serial = a[0];
            data_source = next_id++;
            REQ(data_manager, 0, data_source);
            const char *type = strncmp(drag_text, "file://", 7) ? "text/plain" : "text/uri-list";
            string_request(data_source, 0, type, -1);
            REQ(data_source, 2, 3);
            REQ(data_device, 0, data_source, surface, 0, drag_serial);
        }
    }
    // A drag from another program: said to be taken as a copy, read at the drop and finished.
    if (taking && object == data_device && op == 1 && a[4]) {
        drag_offer = a[4];
        uint32_t accept[32] = {a[0], 11};
        memcpy(accept + 2, "text/plain", 11);
        request(drag_offer, 0, accept, 5, -1);
        REQ(drag_offer, 4, 3, 1);
    }
    if (object == data_device && op == 4 && dropping) drop_now();
    if (object == data_device && op == 4 && taking) {
        REQ(drag_offer, 3);
        REQ(drag_offer, 2);
        uint32_t synced = next_id++;
        REQ(1, 0, synced);
        leaving = synced;
    }
    if (leaving && object == leaving && op == 0) exit(0);
    if (object == data_device && op == 5 && a[0] && paste && !pasted) {
        pasted = 1;
        paste_now();
    }
    if (object == data_source && op == 1) {
        const char *data = !strcmp((const char *)(a + 1), "image/png") ? copy_image : copy_text;
        int to = next_fd();
        if (write(to, data, strlen(data)) < 0) die("write");
        close(to);
        say("sent", 0, 0);
    }
    if (object == pointer) {
        if (op == 0) {
            say("enter", 0, 0);
            set_cursor(a[0]);
        }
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
            int fd = next_fd();
            char *map = fd < 0 ? MAP_FAILED : mmap(NULL, a[1], PROT_READ, MAP_PRIVATE, fd, 0);
            if (map == MAP_FAILED) die("keymap");
            say("keymap", a[1] > 100, strncmp(map, "xkb_keymap", 10) == 0);
        }
        if (op == 1) {
            say("focus", 1, 0);
            if (copy_text && !data_source) {
                data_source = next_id++;
                REQ(data_manager, 0, data_source);
                string_request(data_source, 0, "text/plain;charset=utf-8", -1);
                if (copy_image) string_request(data_source, 0, "image/png", -1);
                REQ(data_device, 1, data_source, a[0]);
            }
        }
        if (op == 3) say("key", a[2], a[3]);
        if (op == 4) say("modifiers", a[1], a[3]);
    }
}

int main(int argc, char **argv) {
    limit = argc > 1 ? atoi(argv[1]) : 0;
    copy_text = argc > 3 && !strcmp(argv[2], "copy") ? argv[3] : NULL;
    copy_image = copy_text && argc > 4 ? argv[4] : NULL;
    paste = argc > 2 && !strcmp(argv[2], "paste");
    if (paste && argc > 3) paste_type = argv[3];
    drag_text = argc > 3 && !strcmp(argv[2], "drag") ? argv[3] : NULL;
    taking = argc > 2 && !strcmp(argv[2], "take");
    dropping = taking || (argc > 2 && !strcmp(argv[2], "drop"));
    locking = argc > 2 && !strcmp(argv[2], "lock");
    viewing = argc > 2 && !strcmp(argv[2], "view");
    if (dropping) paste_type = argc > 3 ? argv[3] : "text/uri-list";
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
                for (size_t k = 0; k < (c->cmsg_len - CMSG_LEN(0)) / sizeof(int); k++)
                    memcpy(&fds[fd_in++ % 16], CMSG_DATA(c) + k * sizeof(int), sizeof(int));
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
                else if (!strcmp(interface, "wl_data_device_manager"))
                    data_manager = bind_global(registry, msg[2], interface, 3);
                else if (!strcmp(interface, "zwp_relative_pointer_manager_v1"))
                    relative_manager = bind_global(registry, msg[2], interface, 1);
                else if (!strcmp(interface, "zwp_pointer_constraints_v1"))
                    constraints = bind_global(registry, msg[2], interface, 1);
                else if (!strcmp(interface, "wl_output"))
                    output = bind_global(registry, msg[2], interface, 2);
                else if (!strcmp(interface, "wp_viewporter"))
                    viewporter = bind_global(registry, msg[2], interface, 1);
                else if (!strcmp(interface, "zxdg_output_manager_v1"))
                    outputs = bind_global(registry, msg[2], interface, 2);
            } else if (object == done && op == 0 && !ready) {
                ready = 1;
                if (!compositor || !shm || !wm_base || !seat) die("globals");
                pointer = next_id++;
                keyboard = next_id++;
                REQ(seat, 0, pointer);
                REQ(seat, 1, keyboard);
                if (data_manager) {
                    data_device = next_id++;
                    REQ(data_manager, 1, data_device, seat);
                }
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
                if (viewing) {
                    if (!viewporter || !outputs || !output) die("globals");
                    viewport = next_id++;
                    xdg_output = next_id++;
                    REQ(viewporter, 1, viewport, surface);
                    // set_destination, or with "bad" a part that is not in the buffer.
                    if (argc > 3)
                        REQ(viewport, 1, 0, 0, 9999 * 256, 9999 * 256);
                    else
                        REQ(viewport, 2, 320, 200);
                    REQ(outputs, 1, xdg_output, output);
                }
                if (locking) {
                    if (!relative_manager || !constraints) die("globals");
                    relative = next_id++;
                    lock = next_id++;
                    REQ(relative_manager, 1, relative, pointer);
                    // For as long as the program runs.
                    REQ(constraints, 1, lock, surface, pointer, 0, 2);
                }
            } else {
                if (locking && object == lock && op == 0) puts("locked");
                if (viewing && object == xdg_output && op == 1)
                    printf("logical %d\n", msg[2] > 0 && msg[3] > 0);
                if (viewing && object == xdg_output && op == 3)
                    printf("output %s\n", (const char *)(msg + 3));
                if (locking && object == relative && op == 0) {
                    // After the time: the movement in 24.8 fixed point.
                    printf("relative %d %d\n", (int32_t)msg[4] / 256, (int32_t)msg[5] / 256);
                    return 0;
                }
                event(object, op, msg + 2);
            }
        }
        memmove(in, in + at, have - at);
        have -= at;
    }
}
