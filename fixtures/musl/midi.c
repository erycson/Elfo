// The ALSA sequencer and the raw MIDI device, by their ioctls: two clients, a subscription, a
// queue, a forked reader and the port of the card, which in the tests gives back what it gets.
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sound/asequencer.h>
#include <sound/asound.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

static int client(int *fd, const char *name) {
    int id = -1;
    *fd = open("/dev/snd/seq", O_RDWR);
    ioctl(*fd, SNDRV_SEQ_IOCTL_CLIENT_ID, &id);
    struct snd_seq_client_info info = {0};
    info.client = id;
    info.type = USER_CLIENT;
    strcpy(info.name, name);
    ioctl(*fd, SNDRV_SEQ_IOCTL_SET_CLIENT_INFO, &info);
    return id;
}

static int port(int fd, int client, unsigned capability) {
    struct snd_seq_port_info p = {0};
    p.addr.client = client;
    p.capability = capability;
    strcpy(p.name, "port");
    return ioctl(fd, SNDRV_SEQ_IOCTL_CREATE_PORT, &p) ? -1 : p.addr.port;
}

static int subscribe(int fd, int sender, int from, int dest, int to) {
    struct snd_seq_port_subscribe s = {0};
    s.sender.client = sender;
    s.sender.port = from;
    s.dest.client = dest;
    s.dest.port = to;
    return ioctl(fd, SNDRV_SEQ_IOCTL_SUBSCRIBE_PORT, &s) ? errno : 0;
}

static struct snd_seq_event event(int type, int queue, unsigned tick) {
    struct snd_seq_event e = {0};
    e.type = type;
    e.queue = queue;
    e.time.tick = tick;
    e.dest.client = SNDRV_SEQ_ADDRESS_SUBSCRIBERS;
    e.data.note.note = 60;
    e.data.note.velocity = 100;
    return e;
}

int main(void) {
    struct stat st;
    stat("/dev/snd/seq", &st);
    printf("node %u:%u %o\n", major(st.st_rdev), minor(st.st_rdev), st.st_mode & 0777);

    int a, b;
    int sender = client(&a, "sender"), receiver = client(&b, "receiver");
    int from = port(a, sender, SNDRV_SEQ_PORT_CAP_READ | SNDRV_SEQ_PORT_CAP_SUBS_READ);
    int to = port(b, receiver, SNDRV_SEQ_PORT_CAP_WRITE | SNDRV_SEQ_PORT_CAP_SUBS_WRITE);
    printf("clients %d %d\n", receiver - sender, from + to);
    int first = subscribe(a, sender, from, receiver, to);
    printf("subscribed %d %d\n", first, subscribe(a, sender, from, receiver, to) == EBUSY);

    int names = 0;
    struct snd_seq_client_info info = {0};
    info.client = -1;
    while (!ioctl(a, SNDRV_SEQ_IOCTL_QUERY_NEXT_CLIENT, &info))
        names |= !strcmp(info.name, "System") | !strcmp(info.name, "Midi Through") << 1 |
                 !strcmp(info.name, "Elfo Windows Audio") << 2 | !strcmp(info.name, "receiver") << 3;
    printf("listed %d\n", names);

    // The note is read by a child that shares the descriptor, when the queue reaches it.
    struct snd_seq_queue_info q = {0};
    ioctl(a, SNDRV_SEQ_IOCTL_CREATE_QUEUE, &q);
    fflush(stdout);
    pid_t child = fork();
    if (!child) {
        struct pollfd p = {b, POLLIN, 0};
        struct snd_seq_event got[2];
        int n = 0;
        while (n < 2 && poll(&p, 1, 5000) == 1)
            n += read(b, got + n, sizeof(got[0]) * (2 - n)) / sizeof(got[0]);
        printf("got %d %d %d %d\n", n, got[0].type, got[1].type, got[0].data.note.note);
        fflush(stdout);
        _exit(0);
    }
    struct snd_seq_event out[2] = {event(SNDRV_SEQ_EVENT_START, q.queue, 0),
                                   event(SNDRV_SEQ_EVENT_NOTE, q.queue, 10)};
    out[0].queue = SNDRV_SEQ_QUEUE_DIRECT;
    out[0].dest.client = SNDRV_SEQ_CLIENT_SYSTEM;
    out[0].dest.port = SNDRV_SEQ_PORT_SYSTEM_TIMER;
    out[0].data.queue.queue = q.queue;
    out[1].data.note.duration = 10;
    printf("wrote %zd\n", write(a, out, sizeof(out)) / (ssize_t)sizeof(out[0]));
    fflush(stdout);
    waitpid(child, NULL, 0);
    struct snd_seq_queue_status status = {0};
    status.queue = q.queue;
    ioctl(a, SNDRV_SEQ_IOCTL_GET_QUEUE_STATUS, &status);
    printf("queue %d %d\n", status.running, status.tick >= 20);
    close(a);
    info.client = sender;
    printf("closed %d\n", ioctl(b, SNDRV_SEQ_IOCTL_GET_CLIENT_INFO, &info) && errno == ENOENT);

    // The raw device, whose made-up port gives back what is written to it.
    int raw = open("/dev/snd/midiC0D0", O_RDWR);
    struct snd_rawmidi_info r = {0};
    r.stream = SNDRV_RAWMIDI_STREAM_OUTPUT;
    ioctl(raw, SNDRV_RAWMIDI_IOCTL_INFO, &r);
    printf("raw %s %u\n", r.subname, r.subdevices_count);
    int again = open("/dev/snd/midiC0D0", O_WRONLY | O_NONBLOCK);
    printf("busy %d\n", again < 0 && errno == EBUSY);
    unsigned char note[3] = {0x90, 60, 100}, back[3] = {0};
    write(raw, note, 3);
    struct pollfd p = {raw, POLLIN, 0};
    int n = 0;
    while (n < 3 && poll(&p, 1, 5000) == 1)
        n += read(raw, back + n, 3 - n);
    printf("back %d %d\n", n, !memcmp(note, back, 3));
    // The bytes of both ways, with what an open device tells.
    char proc[512] = {0};
    FILE *f = fopen("/proc/asound/card0/midi0", "r");
    if (f) {
        fread(proc, 1, sizeof proc - 1, f);
        fclose(f);
    }
    char pid[32];
    snprintf(pid, sizeof pid, "Owner PID    : %d\n", getpid());
    printf("owner %d\n", strstr(proc, pid) != NULL);
    for (char *at = proc; (at = strstr(at, "Owner PID    : "));) {
        for (at += 15; *at >= '0' && *at <= '9'; at++) *at = '#';
    }
    fputs(proc, stdout);
    close(raw);
    puts("done");
    return 0;
}
