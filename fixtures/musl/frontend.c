// A small BuildKit frontend: gRPC over HTTP/2 on stdin and stdout, asking the gateway to solve
// an LLB graph. It reads BUILDKIT_FRONTEND_OPT_* as BuildKit's own frontends do. The image it
// makes has /copied/greeting (from a RUN with a mount and a secret), /dockerfile (mkfile) and
// /merged (from a merge).
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct {
    unsigned char d[1 << 14];
    size_t n;
} buf;

static void die(const char *what) {
    fprintf(stderr, "frontend: %s\n", what);
    exit(1);
}

static void raw(buf *b, const void *p, size_t n) {
    if (b->n + n > sizeof b->d) die("message too large");
    memcpy(b->d + b->n, p, n);
    b->n += n;
}

static void varint(buf *b, uint64_t v) {
    unsigned char c;
    for (; v >= 0x80; v >>= 7) {
        c = (unsigned char)v | 0x80;
        raw(b, &c, 1);
    }
    c = (unsigned char)v;
    raw(b, &c, 1);
}

static void num(buf *b, int field, int64_t v) {
    varint(b, (uint64_t)field << 3);
    varint(b, (uint64_t)v);
}

static void bytes(buf *b, int field, const void *p, size_t n) {
    varint(b, (uint64_t)field << 3 | 2);
    varint(b, n);
    raw(b, p, n);
}

static void str(buf *b, int field, const char *s) { bytes(b, field, s, strlen(s)); }

static void msg(buf *b, int field, const buf *m) { bytes(b, field, m->d, m->n); }

// The next length-delimited field `field` of a message, or NULL.
static const unsigned char *get(const unsigned char *p, size_t len, int field, size_t *out) {
    const unsigned char *end = p + len;
    while (p < end) {
        uint64_t key = 0, v = 0;
        for (int s = 0; p < end; s += 7) {
            key |= (uint64_t)(*p & 0x7f) << s;
            if (!(*p++ & 0x80)) break;
        }
        for (int s = 0; p < end; s += 7) {
            v |= (uint64_t)(*p & 0x7f) << s;
            if (!(*p++ & 0x80)) break;
        }
        if ((key & 7) == 2) {
            if ((int)(key >> 3) == field) {
                *out = v;
                return p;
            }
            p += v;
        }
    }
    return NULL;
}

// ---- SHA-256, the digest by which LLB operations name their inputs ----

static uint32_t rot(uint32_t x, int n) { return x >> n | x << (32 - n); }

static void sha256(const unsigned char *data, size_t len, char *hex) {
    static const uint32_t k[64] = {
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2};
    uint32_t h[8] = {0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                     0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19};
    static unsigned char m[(1 << 14) + 128];
    memset(m, 0, sizeof m);
    memcpy(m, data, len);
    m[len] = 0x80;
    size_t total = (len + 8) / 64 * 64 + 64;
    for (int i = 0; i < 8; i++) m[total - 1 - i] = (unsigned char)((uint64_t)len * 8 >> (8 * i));
    for (size_t o = 0; o < total; o += 64) {
        uint32_t w[64], v[8];
        for (int i = 0; i < 16; i++)
            w[i] = (uint32_t)m[o + 4 * i] << 24 | (uint32_t)m[o + 4 * i + 1] << 16 |
                   (uint32_t)m[o + 4 * i + 2] << 8 | m[o + 4 * i + 3];
        for (int i = 16; i < 64; i++)
            w[i] = w[i - 16] + (rot(w[i - 15], 7) ^ rot(w[i - 15], 18) ^ w[i - 15] >> 3) +
                   w[i - 7] + (rot(w[i - 2], 17) ^ rot(w[i - 2], 19) ^ w[i - 2] >> 10);
        memcpy(v, h, sizeof v);
        for (int i = 0; i < 64; i++) {
            uint32_t a = v[0], e = v[4];
            uint32_t t1 = v[7] + (rot(e, 6) ^ rot(e, 11) ^ rot(e, 25)) +
                          ((e & v[5]) ^ (~e & v[6])) + k[i] + w[i];
            uint32_t t2 = (rot(a, 2) ^ rot(a, 13) ^ rot(a, 22)) +
                          ((a & v[1]) ^ (a & v[2]) ^ (v[1] & v[2]));
            for (int j = 7; j > 0; j--) v[j] = v[j - 1];
            v[4] += t1;
            v[0] = t1 + t2;
        }
        for (int i = 0; i < 8; i++) h[i] += v[i];
    }
    strcpy(hex, "sha256:");
    for (int i = 0; i < 8; i++) sprintf(hex + 7 + 8 * i, "%08x", h[i]);
}

// ---- HTTP/2 ----

static void write_all(const void *p, size_t n) {
    while (n) {
        ssize_t w = write(1, p, n);
        if (w <= 0) die("write");
        p = (const char *)p + w;
        n -= (size_t)w;
    }
}

static void read_all(void *p, size_t n) {
    while (n) {
        ssize_t r = read(0, p, n);
        if (r <= 0) die("the connection closed");
        p = (char *)p + r;
        n -= (size_t)r;
    }
}

static void frame(int type, int flags, uint32_t stream, const void *p, size_t n) {
    unsigned char h[9] = {n >> 16, n >> 8, n, type, flags, stream >> 24, stream >> 16,
                          stream >> 8, stream};
    write_all(h, 9);
    write_all(p, n);
}

static void header(buf *b, const char *name, const char *value) {
    unsigned char zero = 0, n = (unsigned char)strlen(name), v = (unsigned char)strlen(value);
    raw(b, &zero, 1);
    raw(b, &n, 1);
    raw(b, name, n);
    raw(b, &v, 1);
    raw(b, value, v);
}

// Sends one message on a new stream and collects what the answer's stream carries.
static uint32_t stream = 1;

static void send_message(uint32_t id, const buf *m, int last) {
    static buf body;
    body.n = 0;
    unsigned char head[5] = {0, 0, 0, m->n >> 8, m->n};
    raw(&body, head, 5);
    raw(&body, m->d, m->n);
    frame(0, last, id, body.d, body.n);
}

static void open_call(const char *method) {
    char path[128];
    snprintf(path, sizeof path, "/moby.buildkit.v1.frontend.LLBBridge/%s", method);
    buf h = {.n = 0};
    header(&h, ":method", "POST");
    header(&h, ":scheme", "http");
    header(&h, ":path", path);
    header(&h, ":authority", "localhost");
    header(&h, "content-type", "application/grpc");
    header(&h, "te", "trailers");
    frame(1, 4, stream, h.d, h.n);
}

// Waits for the first message of the current stream and leaves the call running.
static void first_message(void) {
    static unsigned char in[1 << 15];
    for (;;) {
        unsigned char f[9];
        read_all(f, 9);
        size_t n = (size_t)f[0] << 16 | (size_t)f[1] << 8 | f[2];
        uint32_t id = ((uint32_t)f[5] << 24 | (uint32_t)f[6] << 16 | (uint32_t)f[7] << 8 | f[8]);
        if (n > sizeof in) die("frame too large");
        read_all(in, n);
        if (f[3] == 4 && !(f[4] & 1)) frame(4, 1, 0, NULL, 0);
        if (f[3] == 6 && !(f[4] & 1)) frame(6, 1, 0, in, n);
        if (id == stream && f[3] == 0) return;
        if (id == stream && f[3] == 3) die("the stream was reset");
    }
}

// A call left running: only its first answer is awaited (a process that started).
static void start_only(const char *method, const buf *request) {
    open_call(method);
    send_message(stream, request, 1);
    first_message();
    stream += 2;
}

static void exchange(const char *method, const buf *request, const buf *then, buf *data) {
    open_call(method);
    send_message(stream, request, !then);
    if (then) send_message(stream, then, 1);

    static unsigned char in[1 << 15];
    data->n = 0;
    for (;;) {
        unsigned char f[9];
        read_all(f, 9);
        size_t n = (size_t)f[0] << 16 | (size_t)f[1] << 8 | f[2];
        uint32_t id = ((uint32_t)f[5] << 24 | (uint32_t)f[6] << 16 | (uint32_t)f[7] << 8 | f[8]);
        if (n > sizeof in) die("frame too large");
        read_all(in, n);
        if (f[3] == 4 && !(f[4] & 1)) frame(4, 1, 0, NULL, 0);
        if (f[3] == 6 && !(f[4] & 1)) frame(6, 1, 0, in, n);
        if (id != stream) continue;
        if (f[3] == 0) raw(data, in, n);
        if ((f[3] == 0 || f[3] == 1) && (f[4] & 1)) break;
        if (f[3] == 3) die("the stream was reset");
    }
    stream += 2;
    if (data->n < 5) {
        fprintf(stderr, "frontend: %s failed\n", method);
        exit(1);
    }
}

// One unary call; the answer message is left in `reply`.
static void call(const char *method, const buf *request, buf *reply) {
    static buf data;
    exchange(method, request, NULL, &data);
    reply->n = 0;
    raw(reply, data.d + 5, data.n - 5);
}

// One ExecProcess: sends `init` and, when rows is not 0, a resize; `text` gets the output.
static void process(const char *id, const buf *init, int rows, char *text, size_t room) {
    static buf request, resize, window, answer;
    request.n = 0;
    str(&request, 1, id);
    msg(&request, 2, init);
    resize.n = 0;
    if (rows) {
        window.n = 0;
        num(&window, 1, rows);
        num(&window, 2, 100);
        str(&resize, 1, id);
        msg(&resize, 4, &window);
    }
    exchange("ExecProcess", &request, rows ? &resize : NULL, &answer);
    size_t length = 0;
    for (size_t at = 0; at + 5 <= answer.n;) {
        size_t n = (size_t)answer.d[at + 3] << 8 | answer.d[at + 4];
        size_t fn, dn;
        const unsigned char *file = get(answer.d + at + 5, n, 3, &fn);
        const unsigned char *data = file ? get(file, fn, 3, &dn) : NULL;
        if (data && length + dn < room) {
            memcpy(text + length, data, dn);
            length += dn;
        }
        at += 5 + n;
    }
    text[length] = 0;
}

static void command(buf *init, const char *script) {
    static buf meta;
    meta.n = 0;
    str(&meta, 1, "/bin/busybox");
    str(&meta, 1, "sh");
    str(&meta, 1, "-c");
    str(&meta, 1, script);
    init->n = 0;
    str(init, 1, "c1");
    msg(init, 2, &meta);
}

// Processes in a container made of the ref: the init, then terminals exec'd into it, with a
// secret in a variable and a resize.
static void in_a_container(const char *ref) {
    static buf request, mount, reply, init, variable;
    static char text[4096];
    str(&request, 1, "c1");
    num(&mount, 1, 0);
    str(&mount, 3, "/");
    str(&mount, 23, ref);
    msg(&request, 2, &mount);
    call("NewContainer", &request, &reply);

    command(&init, "/bin/busybox cat /root.txt");
    process("p1", &init, 0, text, sizeof text);
    if (strcmp(text, "root\n")) die("the init did not answer");
    request.n = 0;
    str(&request, 1, "c1");
    call("ReleaseContainer", &request, &reply);

    // A container whose init waits, for the exec'd ones.
    request.n = 0;
    str(&request, 1, "c2");
    msg(&request, 2, &mount);
    call("NewContainer", &request, &reply);
    command(&init, "/bin/busybox sleep 30");
    init.d[3] = '2';
    static buf held;
    held.n = 0;
    str(&held, 1, "i2");
    msg(&held, 2, &init);
    start_only("ExecProcess", &held);

    command(&init, "test -t 0 && test -t 1 && echo terminal $TOKEN; /bin/busybox sleep 1; /bin/busybox stty size");
    init.d[3] = '2';
    num(&init, 4, 1);
    str(&variable, 1, "token");
    str(&variable, 2, "TOKEN");
    msg(&init, 6, &variable);
    process("p2", &init, 33, text, sizeof text);
    if (!strstr(text, "terminal s3cret")) die(text);
    if (!strstr(text, "33 100")) die(text);
    request.n = 0;
    str(&request, 1, "c2");
    call("ReleaseContainer", &request, &reply);
}

// ---- LLB ----

typedef struct {
    buf def;       // pb.Definition being written
    char last[80]; // the digest of the last operation
} graph;

static void input(buf *op, const char *digest, int index) {
    buf i = {.n = 0};
    str(&i, 1, digest);
    num(&i, 2, index);
    msg(op, 1, &i);
}

static void add(graph *g, const buf *op, char *digest) {
    sha256(op->d, op->n, digest);
    strcpy(g->last, digest);
    msg(&g->def, 1, op);
}

static void source(graph *g, const char *identifier, char *digest) {
    buf s = {.n = 0}, op = {.n = 0};
    str(&s, 1, identifier);
    msg(&op, 3, &s);
    add(g, &op, digest);
}

// Solves the graph whose result is output `index` of `digest`; gives the ref's id.
static void solve(graph *g, const char *digest, int index, char *ref) {
    buf end = {.n = 0}, request = {.n = 0}, reply;
    input(&end, digest, index);
    buf def = g->def;
    msg(&def, 1, &end);
    msg(&request, 1, &def);
    num(&request, 5, 1);
    call("Solve", &request, &reply);
    size_t rn, fn, in;
    const unsigned char *result = get(reply.d, reply.n, 3, &rn);
    const unsigned char *r = result ? get(result, rn, 3, &fn) : NULL;
    const unsigned char *id = r ? get(r, fn, 1, &in) : NULL;
    if (!id || in > 63) die("no ref in the answer");
    memcpy(ref, id, in);
    ref[in] = 0;
}

static const char *option(const char *name) {
    static char key[64];
    for (int i = 0;; i++) {
        snprintf(key, sizeof key, "BUILDKIT_FRONTEND_OPT_%d", i);
        const char *v = getenv(key);
        if (!v) return NULL;
        size_t n = strlen(name);
        if (!strncmp(v, name, n) && v[n] == '=') return v + n + 1;
    }
}

int main(void) {
    write_all("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n", 24);
    frame(4, 0, 0, NULL, 0);

    static buf empty, reply, request;
    call("Ping", &empty, &reply);
    size_t n;
    if (!get(reply.d, reply.n, 1, &n)) die("no capabilities");

    const char *greeting = option("build-arg:GREETING");
    if (!greeting) greeting = "hello";
    const char *filename = option("filename");

    // The Dockerfile, from the client.
    static graph files;
    char dockerfile[80], ref[64];
    source(&files, "local://dockerfile", dockerfile);
    solve(&files, dockerfile, 0, ref);
    str(&request, 1, ref);
    str(&request, 2, filename ? filename : "Dockerfile");
    call("ReadFile", &request, &reply);
    size_t text_length;
    const unsigned char *text = get(reply.d, reply.n, 1, &text_length);
    if (!text) die("an empty Dockerfile");

    // RUN on busybox: writes into the mount /out and the root.
    static graph g;
    static buf exec, meta, mount, secret, op;
    char base[80], run[80];
    source(&g, "docker-image://bb", base);
    char script[256];
    snprintf(script, sizeof script, "echo %s $TOKEN > /out/greeting; echo root > /root.txt; exit 3",
             greeting);
    str(&meta, 1, "/bin/busybox");
    str(&meta, 1, "sh");
    str(&meta, 1, "-c");
    str(&meta, 1, script);
    str(&meta, 3, "/");
    bytes(&meta, 12, "\x00\x03", 2); // validExitCodes, packed
    msg(&exec, 1, &meta);
    num(&mount, 1, 0);
    str(&mount, 3, "/");
    num(&mount, 4, 0);
    msg(&exec, 2, &mount);
    mount.n = 0;
    num(&mount, 1, -1);
    str(&mount, 3, "/out");
    num(&mount, 4, 1);
    msg(&exec, 2, &mount);
    str(&secret, 1, "token");
    str(&secret, 2, "TOKEN");
    num(&secret, 3, 1);
    msg(&exec, 5, &secret);
    input(&op, base, 0);
    msg(&op, 2, &exec);
    add(&g, &op, run);

    // File actions: copy what /out got onto the base, then write the Dockerfile's text.
    static buf file, action, copy, mkfile;
    char written[80];
    str(&copy, 1, "/greeting");
    str(&copy, 2, "/copied/greeting");
    num(&copy, 4, -1);
    num(&copy, 8, 1);
    num(&action, 1, 0);
    num(&action, 2, 1);
    num(&action, 3, -1);
    msg(&action, 4, &copy);
    msg(&file, 2, &action);
    action.n = 0;
    str(&mkfile, 1, "/dockerfile");
    num(&mkfile, 2, 0644);
    bytes(&mkfile, 3, text, text_length);
    num(&action, 1, 2);
    num(&action, 2, -1);
    num(&action, 3, 0);
    msg(&action, 5, &mkfile);
    msg(&file, 2, &action);
    op.n = 0;
    input(&op, base, 0);
    input(&op, run, 1);
    msg(&op, 4, &file);
    add(&g, &op, written);

    // What the command changed on its root, alone.
    static buf diff, side;
    char changed[80];
    num(&side, 1, 0);
    msg(&diff, 1, &side);
    side.n = 0;
    num(&side, 1, 1);
    msg(&diff, 2, &side);
    op.n = 0;
    input(&op, base, 0);
    input(&op, run, 0);
    msg(&op, 7, &diff);
    add(&g, &op, changed);

    // A file of its own, merged with the difference and the written files.
    static buf alone;
    char extra[80], merged[80];
    action.n = 0;
    mkfile.n = 0;
    str(&mkfile, 1, "/merged");
    num(&mkfile, 2, 0644);
    str(&mkfile, 3, "merged\n");
    num(&action, 1, -1);
    num(&action, 2, -1);
    num(&action, 3, 0);
    msg(&action, 5, &mkfile);
    msg(&alone, 2, &action);
    op.n = 0;
    msg(&op, 4, &alone);
    add(&g, &op, extra);

    static buf merge, part;
    op.n = 0;
    input(&op, written, 0);
    input(&op, changed, 0);
    input(&op, extra, 0);
    for (int i = 0; i < 3; i++) {
        part.n = 0;
        num(&part, 1, i);
        msg(&merge, 1, &part);
    }
    msg(&op, 6, &merge);
    add(&g, &op, merged);
    solve(&g, merged, 0, ref);

    request.n = 0;
    str(&request, 1, ref);
    str(&request, 2, "/root.txt");
    call("StatFile", &request, &reply);

    in_a_container(ref);

    static buf done, result, reference, entry;
    str(&reference, 1, ref);
    msg(&result, 3, &reference);
    str(&entry, 1, "containerimage.config");
    str(&entry, 2,
        "{\"config\":{\"Cmd\":[\"/bin/busybox\",\"cat\",\"/copied/greeting\",\"/root.txt\","
        "\"/merged\",\"/dockerfile\"]}}");
    msg(&result, 10, &entry);
    msg(&done, 1, &result);
    call("Return", &done, &reply);
    return 0;
}
