// SCTP one-to-one and one-to-many sockets. Build:
//   python -m ziglang cc -target x86_64-linux-musl -static -O1 -s -o sctp sctp.c
#include <arpa/inet.h>
#include <errno.h>
#include <netdb.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define SCTP 132
#define SCTP_EVENTS 11
#define NOTIFICATION 0x8000

struct info { // struct sctp_sndrcvinfo
    uint16_t stream, ssn, flags, pad;
    uint32_t ppid, context, ttl, tsn, cumtsn;
    int32_t assoc;
};

static void check(int ok, const char *what) {
    if (!ok) {
        printf("failed: %s (%s)\n", what, strerror(errno));
        exit(1);
    }
}

static struct sockaddr_in at(const char *ip, int port) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, ip, &a.sin_addr);
    return a;
}

static void subscribe(int s) {
    unsigned char events[10] = {1, 1}; // data_io and association
    check(setsockopt(s, SCTP, SCTP_EVENTS, events, sizeof events) == 0, "events");
}

static void put(int s, const struct sockaddr_in *to, const char *text, int stream, int ppid) {
    char control[CMSG_SPACE(sizeof(struct info))] = {0};
    struct iovec v = {(void *)text, strlen(text)};
    struct msghdr m = {.msg_name = (void *)to,
                       .msg_namelen = to ? sizeof *to : 0,
                       .msg_iov = &v,
                       .msg_iovlen = 1,
                       .msg_control = control,
                       .msg_controllen = sizeof control};
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    c->cmsg_level = SCTP;
    c->cmsg_type = 1; // SCTP_SNDRCV
    c->cmsg_len = CMSG_LEN(sizeof(struct info));
    struct info i = {.stream = stream, .ppid = htonl(ppid)};
    memcpy(CMSG_DATA(c), &i, sizeof i);
    check(sendmsg(s, &m, 0) == (ssize_t)strlen(text), "sendmsg");
}

// One read, printed; returns the flags.
static int get(int s, char *buf, size_t size, struct sockaddr_in *from, const char *who) {
    char control[256];
    struct iovec v = {buf, size};
    struct msghdr m = {.msg_name = from,
                       .msg_namelen = from ? sizeof *from : 0,
                       .msg_iov = &v,
                       .msg_iovlen = 1,
                       .msg_control = control,
                       .msg_controllen = sizeof control};
    ssize_t n = recvmsg(s, &m, 0);
    check(n >= 0, "recvmsg");
    if (m.msg_flags & NOTIFICATION) {
        printf("%s notification type=%#x state=%d\n", who, *(uint16_t *)buf, *(uint16_t *)(buf + 8));
        return m.msg_flags;
    }
    struct info i = {0};
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c))
        if (c->cmsg_level == SCTP && c->cmsg_type == 1)
            memcpy(&i, CMSG_DATA(c), sizeof i);
    printf("%s got '%.*s' stream=%d ppid=%u eor=%d\n", who, (int)n, buf, i.stream, ntohl(i.ppid),
           !!(m.msg_flags & MSG_EOR));
    return m.msg_flags;
}

static const char *server_ip = "127.0.0.1";

static void *one_client(void *x) {
    (void)x;
    int c = socket(AF_INET, SOCK_STREAM, SCTP);
    check(c >= 0, "socket");
    struct sockaddr_in a = at(server_ip, 5000);
    check(connect(c, (void *)&a, sizeof a) == 0, "connect");
    check(send(c, "first", 5, 0) == 5, "send");
    put(c, 0, "second message", 3, 46);
    char buf[64];
    subscribe(c);
    get(c, buf, sizeof buf, 0, "client");
    close(c);
    return 0;
}

static void serve(void) {
    int l = socket(AF_INET, SOCK_STREAM, SCTP);
    struct sockaddr_in a = at("0.0.0.0", 5000);
    check(bind(l, (void *)&a, sizeof a) == 0, "bind");
    check(listen(l, 4) == 0, "listen");
    puts("listening");
    int s = accept(l, 0, 0);
    check(s >= 0, "accept");
    subscribe(s);
    char buf[64];
    get(s, buf, sizeof buf, 0, "server");
    get(s, buf, sizeof buf, 0, "server");
    put(s, 0, "reply", 1, 7);
    check(read(s, buf, sizeof buf) == 0, "end of the association");
}

static void one_to_one(void) {
    int l = socket(AF_INET, SOCK_STREAM, SCTP);
    check(l >= 0, "socket");
    struct sockaddr_in a = at("0.0.0.0", 5000);
    check(bind(l, (void *)&a, sizeof a) == 0, "bind");
    check(listen(l, 4) == 0, "listen");
    // TCP has its own ports: nobody listens on 5000 there.
    int t = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in to = at("127.0.0.1", 5000);
    check(connect(t, (void *)&to, sizeof to) == -1 && errno == ECONNREFUSED, "tcp refused");
    close(t);
    pthread_t thread;
    pthread_create(&thread, 0, one_client, 0);
    int s = accept(l, 0, 0);
    check(s >= 0, "accept");
    subscribe(s);
    usleep(100000); // both messages are there, and are read one at a time
    char buf[64];
    get(s, buf, sizeof buf, 0, "server");
    int flags = get(s, buf, 6, 0, "server");
    struct pollfd p = {s, POLLIN, 0};
    check(poll(&p, 1, 0) == 1, "the rest is readable");
    while (!(flags & MSG_EOR))
        flags = get(s, buf, 6, 0, "server");
    put(s, 0, "reply", 1, 7);
    pthread_join(thread, 0);
    check(read(s, buf, sizeof buf) == 0, "end of the association");
    close(s);
    close(l);
}

static void *many_client(void *name) {
    int c = socket(AF_INET, SOCK_SEQPACKET, SCTP);
    check(c >= 0, "socket");
    struct sockaddr_in a = at(server_ip, 5001), from;
    put(c, &a, name, 2, 9);
    char buf[64];
    get(c, buf, sizeof buf, &from, "client");
    check(ntohs(from.sin_port) == 5001, "from the server's port");
    close(c);
    return 0;
}

static void one_to_many(void) {
    int s = socket(AF_INET, SOCK_SEQPACKET, SCTP);
    check(s >= 0, "socket");
    subscribe(s);
    struct sockaddr_in a = at("0.0.0.0", 5001);
    check(bind(s, (void *)&a, sizeof a) == 0, "bind");
    check(listen(s, 4) == 0, "listen");
    const char *names[] = {"alpha", "beta"};
    for (int k = 0; k < 2; k++) {
        pthread_t thread;
        pthread_create(&thread, 0, many_client, (void *)names[k]);
        int ended = 0;
        while (!ended) {
            struct pollfd p = {s, POLLIN, 0};
            check(poll(&p, 1, 5000) == 1, "poll");
            char buf[64];
            struct sockaddr_in from;
            int flags = get(s, buf, sizeof buf, &from, "server");
            if (flags & NOTIFICATION)
                ended = *(uint16_t *)(buf + 8) == 3;
            else
                put(s, &from, "welcome", 0, 0);
        }
        pthread_join(thread, 0);
    }
}

static int listening(int port) {
    int s = socket(AF_INET, SOCK_SEQPACKET, SCTP);
    check(s >= 0, "socket");
    struct sockaddr_in a = at("0.0.0.0", port);
    check(bind(s, (void *)&a, sizeof a) == 0, "bind");
    check(listen(s, 4) == 0, "listen");
    return s;
}

// A client that says hello and reads `answers` replies.
static void asker(const char *name, int port, int answers) {
    int c = socket(AF_INET, SOCK_SEQPACKET, SCTP);
    check(c >= 0, "socket");
    struct sockaddr_in a = at("127.0.0.1", port), from;
    put(c, &a, name, 0, 0);
    char buf[64];
    while (answers--)
        get(c, buf, sizeof buf, &from, name);
    exit(0);
}

static void end(pid_t child) {
    int status;
    check(waitpid(child, &status, 0) == child && status == 0, "child");
}

// A one-to-many socket shared with forked processes, as it is shared on Linux.
static void forked(void) {
    char buf[64];
    struct sockaddr_in from;
    // A worker answers, then the parent writes to the association the worker's read made.
    int s = listening(5002), note[2];
    check(pipe(note) == 0, "pipe");
    pid_t worker = fork();
    if (!worker) {
        get(s, buf, sizeof buf, &from, "worker");
        put(s, &from, "from the worker", 0, 0);
        check(write(note[1], &from, sizeof from) == sizeof from, "note");
        sleep(1); // shares the socket while the parent writes
        exit(0);
    }
    pid_t client = fork();
    if (!client) {
        close(s);
        asker("first", 5002, 2);
    }
    check(read(note[0], &from, sizeof from) == sizeof from, "note");
    put(s, &from, "from the parent", 0, 0);
    end(client);
    end(worker);
    close(s);
    // A server that goes on in the child, the parent having closed the socket.
    s = listening(5003);
    pid_t server = fork();
    if (!server) {
        usleep(100000);
        client = fork();
        if (!client) {
            close(s);
            asker("second", 5003, 1);
        }
        get(s, buf, sizeof buf, &from, "server");
        put(s, &from, "from the child", 0, 0);
        end(client);
        exit(0);
    }
    close(s);
    end(server);
}

struct __attribute__((packed, aligned(4))) peer_info { // struct sctp_paddrinfo
    int32_t assoc;
    struct sockaddr_storage address;
    int32_t state;
    uint32_t cwnd, srtt, rto, mtu;
};

struct status { // struct sctp_status
    int32_t assoc, state;
    uint32_t rwnd;
    uint16_t unacked, pending, in, out;
    uint32_t fragmentation;
    struct peer_info primary;
};

// What `sctp_getpaddrs` and `sctp_getladdrs` of libsctp do.
static void list(int s, int option, int assoc, const char *what) {
    union {
        struct {
            int32_t assoc;
            uint32_t count;
        } head;
        char bytes[512];
    } v = {.head = {assoc, 0}};
    socklen_t n = sizeof v;
    check(getsockopt(s, SCTP, option, &v, &n) == 0, what);
    char *at = v.bytes + 8;
    printf("%s %u:", what, v.head.count);
    for (uint32_t k = 0; k < v.head.count; k++, at += sizeof(struct sockaddr_in)) {
        struct sockaddr_in a;
        memcpy(&a, at, sizeof a);
        printf(" %s:%s", inet_ntoa(a.sin_addr), ntohs(a.sin_port) >= 5000 && ntohs(a.sin_port) <= 5004 ? "server" : "client");
    }
    printf(" length=%d\n", (int)n);
}

static void described(int s, int assoc) {
    list(s, 108, assoc, "peer");
    list(s, 109, assoc, "local");
    struct status st = {.assoc = assoc};
    socklen_t n = sizeof st;
    check(getsockopt(s, SCTP, 14, &st, &n) == 0, "status");
    struct sockaddr_in *primary = (void *)&st.primary.address;
    printf("status %d state=%d streams=%d primary=%s mtu=%s\n", (int)n, st.state, st.out,
           inet_ntoa(primary->sin_addr), st.primary.mtu ? "set" : "none");
    struct peer_info info = st.primary;
    n = sizeof info;
    check(getsockopt(s, SCTP, 15, &info, &n) == 0, "peer information");
    printf("peer information %d state=%d rto=%u\n", (int)n, info.state, info.rto);
}

static void addresses(void) {
    int l = socket(AF_INET, SOCK_STREAM, SCTP);
    struct sockaddr_in a = at("0.0.0.0", 5002);
    check(bind(l, (void *)&a, sizeof a) == 0 && listen(l, 4) == 0, "listen");
    list(l, 109, 0, "endpoint");
    int c = socket(AF_INET, SOCK_STREAM, SCTP);
    a = at("127.0.0.1", 5002);
    check(connect(c, (void *)&a, sizeof a) == 0, "connect");
    int s = accept(l, 0, 0);
    check(s >= 0, "accept");
    described(c, 0);
    described(s, 0);
    close(c);
    close(s);
    // On a one-to-many socket the association is named by its id.
    int many = socket(AF_INET, SOCK_SEQPACKET, SCTP);
    subscribe(many);
    struct sockaddr_in to = at("127.0.0.1", 5002), from;
    put(many, &to, "hello", 0, 0);
    s = accept(l, 0, 0);
    check(s >= 0, "accept");
    char buf[64];
    get(s, buf, sizeof buf, 0, "server");
    put(s, 0, "back", 0, 0);
    union {
        char bytes[64];
        uint32_t words[16];
    } notification;
    check(recv(many, notification.bytes, sizeof notification, 0) > 0, "notification");
    // sac_assoc_id of SCTP_ASSOC_CHANGE.
    described(many, notification.words[4]);
}

// Notice a lost path within seconds (Linux takes minutes by default).
static void impatient(int s) {
    uint32_t rto[4] = {0, 200, 400, 100}; // association, initial, max, min
    check(setsockopt(s, SCTP, 0, rto, sizeof rto) == 0, "rto");
    unsigned char parameters[156] = {0}; // struct sctp_paddrparams
    uint32_t interval = 200, flags = 1;  // SPP_HB_ENABLE
    uint16_t retransmissions = 1;
    memcpy(parameters + 132, &interval, 4);
    memcpy(parameters + 136, &retransmissions, 2);
    memcpy(parameters + 146, &flags, 4);
    check(setsockopt(s, SCTP, 9, parameters, sizeof parameters) == 0, "heartbeat");
    unsigned char events[10] = {1, 1, 1}; // data_io, association and address
    check(setsockopt(s, SCTP, SCTP_EVENTS, events, sizeof events) == 0, "events");
}

// Reads until a message, or until the peer's address changes to `state` (-1: none wanted).
// Returns 0 at the end of the association.
static int hear(int s, const char *who, int state, char *text, size_t size) {
    for (;;) {
        char buf[256];
        struct iovec v = {buf, sizeof buf};
        struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1};
        struct pollfd p = {s, POLLIN, 0};
        check(poll(&p, 1, 60000) == 1, "poll");
        ssize_t n = recvmsg(s, &m, 0);
        check(n >= 0, "recvmsg");
        if (!n)
            return 0;
        if (m.msg_flags & NOTIFICATION) {
            if (*(uint16_t *)buf != 0x8002)
                continue;
            struct sockaddr_in *a = (void *)(buf + 8);
            int now = *(int *)(buf + 136);
            // Available (0) or unreachable (1); the confirmation of a new path is not told.
            if (now > 1)
                continue;
            printf("%s: %s is %s (%d bytes)\n", who, inet_ntoa(a->sin_addr),
                   now ? "unreachable" : "available", (int)n);
            if (now == state)
                return 1;
            continue;
        }
        snprintf(text, size, "%.*s", (int)n, buf);
        printf("%s got '%s'\n", who, text);
        return 1;
    }
}

static int path_state(int s, const char *ip) {
    struct peer_info info = {0};
    struct sockaddr_in a = at(ip, 5000);
    memcpy(&info.address, &a, sizeof a);
    socklen_t n = sizeof info;
    check(getsockopt(s, SCTP, 15, &info, &n) == 0, "peer information");
    return info.state;
}

// A server with an address on each of two networks, and its client, told when the first
// network is disconnected from the client and connected again.
static void serve_both(void) {
    int l = socket(AF_INET, SOCK_STREAM, SCTP);
    struct sockaddr_in a = at("0.0.0.0", 5000);
    check(bind(l, (void *)&a, sizeof a) == 0 && listen(l, 4) == 0, "listen");
    puts("listening");
    int s = accept(l, 0, 0);
    check(s >= 0, "accept");
    impatient(s);
    list(s, 108, 0, "peer");
    list(s, 109, 0, "local");
    char text[64], answer[80];
    while (hear(s, "server", -1, text, sizeof text)) {
        snprintf(answer, sizeof answer, "%s too", text);
        check(send(s, answer, strlen(answer), 0) > 0, "send");
    }
}

static void say(int s, const char *what) {
    check(send(s, what, strlen(what), 0) > 0, "send");
    char text[64];
    // Changes of address may come before the answer.
    do
        check(hear(s, "client", -1, text, sizeof text), "answer");
    while (strncmp(text, what, strlen(what)));
}

static void call_both(const char *ip, const char *first, const char *second) {
    int c = socket(AF_INET, SOCK_STREAM, SCTP);
    struct sockaddr_in a = at(ip, 5000);
    check(connect(c, (void *)&a, sizeof a) == 0, "connect");
    impatient(c);
    list(c, 108, 0, "peer");
    list(c, 109, 0, "local");
    say(c, "one");
    puts("ready");
    char text[64];
    check(hear(c, "client", 1, text, sizeof text), "lost");
    say(c, "two");
    printf("paths %d %d\n", path_state(c, first), path_state(c, second));
    list(c, 108, 0, "peer");
    puts("lost");
    check(hear(c, "client", 0, text, sizeof text), "back");
    say(c, "three");
    printf("paths %d %d\n", path_state(c, first), path_state(c, second));
    close(c);
}

static void tried(int ok, const char *what) {
    printf("%s: %s\n", what, ok == 0 ? "done" : strerror(errno));
}

// `sctp_bindx` and `sctp_connectx` of libsctp, with addresses of the loopback.
static void bound_to_several(void) {
    struct sockaddr_in two[2] = {at("127.0.0.1", 5004), at("127.0.0.2", 5004)};
    int l = socket(AF_INET, SOCK_STREAM, SCTP);
    check(l >= 0, "socket");
    tried(setsockopt(l, SCTP, 100, two, sizeof two), "add two");
    check(listen(l, 4) == 0, "listen");
    list(l, 109, 0, "bound");
    int c = socket(AF_INET, SOCK_STREAM, SCTP);
    check(setsockopt(c, SCTP, 110, two, sizeof two) >= 0, "connectx");
    int s = accept(l, 0, 0);
    check(s >= 0, "accept");
    list(c, 108, 0, "peer");
    // The primary address can be any of the peer's.
    struct {
        int32_t assoc;
        char address[128];
        char pad[4];
    } primary = {0};
    memcpy(primary.address, &two[1], sizeof two[1]);
    tried(setsockopt(c, SCTP, 6, &primary, 132), "primary");
    memset(primary.address, 0, sizeof primary.address);
    socklen_t n = 132;
    check(getsockopt(c, SCTP, 6, &primary, &n) == 0, "primary");
    printf("primary is %s\n", inet_ntoa(((struct sockaddr_in *)primary.address)->sin_addr));
    check(send(c, "over two", 8, 0) == 8, "send");
    char buf[16] = {0};
    check(read(s, buf, sizeof buf - 1) == 8, "read");
    puts(buf);
    tried(setsockopt(l, SCTP, 101, &two[1], sizeof two[1]), "remove one");
    list(l, 109, 0, "bound");
    tried(setsockopt(l, SCTP, 101, &two[0], sizeof two[0]), "remove the last");
    tried(setsockopt(l, SCTP, 101, &two[1], sizeof two[1]), "remove it again");
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    if (argc > 2 && !strcmp(argv[1], "call")) {
        // To a `serve` in another container.
        struct addrinfo *found;
        check(getaddrinfo(argv[2], 0, &(struct addrinfo){.ai_family = AF_INET}, &found) == 0, "name");
        static char ip[INET_ADDRSTRLEN];
        inet_ntop(AF_INET, &((struct sockaddr_in *)found->ai_addr)->sin_addr, ip, sizeof ip);
        server_ip = ip;
        one_client(0);
    } else if (argc > 4 && !strcmp(argv[1], "call-both"))
        call_both(argv[2], argv[3], argv[4]);
    else if (argc > 1 && !strcmp(argv[1], "bindx"))
        bound_to_several();
    else if (argc > 1 && !strcmp(argv[1], "serve-both"))
        serve_both();
    else if (argc > 1 && !strcmp(argv[1], "serve"))
        serve();
    else if (argc > 1 && !strcmp(argv[1], "many"))
        one_to_many();
    else if (argc > 1 && !strcmp(argv[1], "forked"))
        forked();
    else if (argc > 1 && !strcmp(argv[1], "addresses"))
        addresses();
    else
        one_to_one();
    puts("done");
    return 0;
}
