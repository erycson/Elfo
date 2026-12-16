// Speaks PulseAudio's native protocol to the server of the container: loads null sinks and a
// loopback, uploads a sample through a memfd, plays it and records it at the other end. Then a
// stream of its own, heard alone and moved, the simple protocol and the echo canceller.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define NONE 0xffffffffu
#define LENGTH 19200

static int fd;
static uint8_t out[4096], in[1 << 17];
static size_t at, got;
static uint32_t tag, record_channel = NONE;
static long heard;
static int released, moved;

static void put(const void *p, size_t n) {
    memcpy(out + at, p, n);
    at += n;
}
static void byte(uint8_t v) { put(&v, 1); }
static void word(uint32_t v) {
    v = htonl(v);
    put(&v, 4);
}
static void u32(uint32_t v) { byte('L'), word(v); }
static void str(const char *s) {
    if (!s) {
        byte('N');
        return;
    }
    byte('t'), put(s, strlen(s) + 1);
}
static void boolean(int v) { byte(v ? '1' : '0'); }
static void spec(void) { byte('a'), byte(3), byte(2), word(48000); }
static void map(void) { byte('m'), byte(2), byte(1), byte(2); }
static void proplist(void) { byte('P'), byte('N'); }

static void frame(uint32_t channel, uint32_t flags, const void *p, uint32_t n) {
    uint32_t head[5] = {htonl(n), htonl(channel), 0, 0, htonl(flags)};
    if (write(fd, head, 20) != 20 || write(fd, p, n) != (ssize_t)n)
        exit(2);
}

static void begin(uint32_t command) {
    at = 0;
    u32(command), u32(++tag);
}

// Takes one packet; returns the arguments of the reply to the last request, if it is that.
static const uint8_t *packet(void) {
    static uint8_t body[1 << 17];
    while (got < 20 || got < 20 + ntohl(*(uint32_t *)in)) {
        ssize_t n = read(fd, in + got, sizeof in - got);
        if (n <= 0)
            exit(3);
        got += n;
    }
    uint32_t head[5];
    memcpy(head, in, 20);
    uint32_t length = ntohl(head[0]), channel = ntohl(head[1]), flags = ntohl(head[4]);
    memcpy(body, in + 20, length);
    memmove(in, in + 20 + length, got - 20 - length);
    got -= 20 + length;
    if (flags == 0x40000000u) {
        released = ntohl(head[2]) == 7;
    } else if (channel == record_channel && channel != NONE) {
        for (uint32_t i = 0; i + 1 < length; i += 2) {
            int16_t v = (int16_t)(body[i] | body[i + 1] << 8);
            heard += v > 4090 && v < 4102;
        }
    } else if (channel == NONE && length >= 10) {
        uint32_t command = ntohl(*(uint32_t *)(body + 1));
        uint32_t of = ntohl(*(uint32_t *)(body + 6));
        if (of == tag && command == 0) {
            printf("error %u of request %u\n", ntohl(*(uint32_t *)(body + 11)), tag);
            exit(4);
        }
        // PLAYBACK_STREAM_MOVED: the channel and its new sink.
        if (of == NONE && command == 78)
            moved = ntohl(*(uint32_t *)(body + 16));
        if (of == tag && command == 2)
            return body + 10;
    }
    return NULL;
}

// Sends the request and returns the first number of its reply.
static uint32_t ask(void) {
    frame(NONE, 0, out, at);
    const uint8_t *reply;
    while (!(reply = packet()))
        ;
    return ntohl(*(uint32_t *)(reply + 1));
}

static uint32_t load(const char *name, const char *arguments) {
    begin(51), str(name), str(arguments);
    return ask();
}

static void record(const char *source, uint32_t direct) {
    begin(5), spec(), map(), u32(NONE), str(source), u32(NONE), boolean(0), u32(4800);
    for (int i = 0; i < 9; i++)
        boolean(0);
    proplist(), u32(direct), boolean(0), boolean(0), boolean(0);
    byte('B'), byte(0), byte('v'), byte(2), word(0x10000), word(0x10000);
    for (int i = 0; i < 5; i++)
        boolean(0);
    record_channel = ask();
}

// Whether 4096s arrive at the recording stream within some seconds.
static int hears(long samples) {
    time_t until = time(NULL) + 10;
    while (heard < samples && time(NULL) < until)
        packet();
    return heard >= samples;
}

static void unrecord(void) {
    begin(6), u32(record_channel);
    frame(NONE, 0, out, at);
    record_channel = NONE;
    while (!packet())
        ;
    heard = 0;
}

// A plugin of the container, at half gain, between samples of twice the level and a null sink.
static int ladspa(int16_t *samples) {
    for (int i = 0; i < LENGTH / 2; i++)
        samples[i] = 8192;
    load("module-null-sink", "sink_name=out");
    load("module-ladspa-sink", "sink_name=amp sink_master=out plugin=amp label=amp control=0.5");
    load("module-simple-protocol-unix", "socket=/tmp/simple sink=amp rate=48000");
    record("out.monitor", NONE);
    struct sockaddr_un s = {AF_UNIX, "/tmp/simple"};
    int simple = socket(AF_UNIX, SOCK_STREAM, 0);
    if (connect(simple, (struct sockaddr *)&s, sizeof s) ||
        write(simple, samples, LENGTH) != LENGTH)
        return 7;
    close(simple);
    alarm(30);
    printf("ladspa %d\n", hears(LENGTH / 4));
    return 0;
}

int main(int argc, char **argv) {
    struct sockaddr_un a = {AF_UNIX, "/tmp/.elfo-audio/native"};
    fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (connect(fd, (struct sockaddr *)&a, sizeof a))
        return 1;

    // Version 32 with shared memory and memfd.
    begin(8), u32(32 | 0x80000000u | 0x40000000u), byte('x'), word(256);
    memset(out + at, 0, 256), at += 256;
    printf("memfd %d\n", (ask() & 0x40000000u) != 0);
    begin(9), proplist(), ask();
    if (argc > 1) {
        static int16_t doubled[LENGTH / 2];
        return ladspa(doubled);
    }

    load("module-null-sink", "sink_name=first");
    load("module-null-sink", "sink_name=second");
    uint32_t loopback = load("module-loopback", "source=first.monitor sink=second latency_msec=30");

    begin(5), spec(), map(), u32(NONE), str("second.monitor"), u32(NONE), boolean(0), u32(4800);
    for (int i = 0; i < 9; i++)
        boolean(0);
    proplist(), u32(NONE), boolean(0), boolean(0), boolean(0);
    byte('B'), byte(0), byte('v'), byte(2), word(0x10000), word(0x10000);
    for (int i = 0; i < 5; i++)
        boolean(0);
    record_channel = ask();

    // The block of samples, in a memfd the server is given.
    int memory = memfd_create("samples", 0);
    int16_t samples[LENGTH / 2];
    for (int i = 0; i < LENGTH / 2; i++)
        samples[i] = 4096;
    if (write(memory, samples, LENGTH) != LENGTH)
        return 5;
    begin(103), u32(42);
    uint32_t head[5] = {htonl(at), htonl(NONE), 0, 0, 0};
    uint8_t whole[128];
    memcpy(whole, head, 20), memcpy(whole + 20, out, at);
    struct iovec v = {whole, 20 + at};
    char control[CMSG_SPACE(sizeof(int))] = {0};
    struct msghdr m = {0};
    m.msg_iov = &v, m.msg_iovlen = 1;
    m.msg_control = control, m.msg_controllen = sizeof control;
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    c->cmsg_level = SOL_SOCKET, c->cmsg_type = SCM_RIGHTS, c->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(c), &memory, sizeof(int));
    if (sendmsg(fd, &m, 0) != (ssize_t)v.iov_len)
        return 6;

    begin(15), str("tone"), spec(), map(), u32(LENGTH), proplist();
    uint32_t upload = ask();
    uint32_t reference[4] = {htonl(7), htonl(42), 0, htonl(LENGTH)};
    frame(upload, 0xa0000000u, reference, sizeof reference);
    begin(17), u32(upload);
    frame(NONE, 0, out, at);
    while (!packet())
        ;
    printf("released %d\n", released);

    begin(18), u32(NONE), str("first"), u32(NONE), str("tone"), proplist();
    ask();
    alarm(30);
    time_t until = time(NULL) + 10;
    while (heard < LENGTH / 2 && time(NULL) < until)
        packet();
    printf("heard %d\n", heard >= LENGTH / 2);

    begin(52), u32(loopback);
    frame(NONE, 0, out, at);
    while (!packet())
        ;
    unrecord();

    // A playback stream on the first sink, and a record of that stream alone.
    begin(3), spec(), map(), u32(NONE), str("first"), u32(NONE), boolean(0);
    u32(NONE), u32(0), u32(NONE), u32(0), byte('v'), byte(2), word(0x10000), word(0x10000);
    for (int i = 0; i < 9; i++)
        boolean(0);
    proplist(), boolean(1), boolean(0);
    for (int i = 0; i < 5; i++)
        boolean(0);
    byte('B'), byte(0);
    frame(NONE, 0, out, at);
    const uint8_t *reply;
    while (!(reply = packet()))
        ;
    uint32_t stream = ntohl(*(uint32_t *)(reply + 1));
    uint32_t input = ntohl(*(uint32_t *)(reply + 6));
    record(NULL, input);
    frame(stream, 0, samples, LENGTH);
    printf("alone %d\n", hears(LENGTH / 4));
    unrecord();
    begin(67), u32(input), u32(NONE), str("second");
    frame(NONE, 0, out, at);
    while (!packet())
        ;
    printf("moved %d\n", moved != 0);

    // Raw samples into a sink, heard at its monitor.
    load("module-simple-protocol-unix", "socket=/tmp/simple sink=first rate=48000");
    record("first.monitor", NONE);
    struct sockaddr_un s = {AF_UNIX, "/tmp/simple"};
    int simple = socket(AF_UNIX, SOCK_STREAM, 0);
    if (connect(simple, (struct sockaddr *)&s, sizeof s) ||
        write(simple, samples, LENGTH) != LENGTH)
        return 7;
    close(simple);
    printf("simple %d\n", hears(LENGTH / 4));
    unrecord();

    load("module-null-source", "source_name=mic");
    uint32_t canceller = load("module-echo-cancel",
                              "source_master=mic sink_master=second source_name=clean");
    load("module-equalizer-sink", "sink_name=equal sink_master=first");
    record("equal.monitor", NONE);
    unrecord();
    record("clean", NONE);
    unrecord();
    begin(52), u32(canceller);
    frame(NONE, 0, out, at);
    while (!packet())
        ;
    puts("done");
    return 0;
}
