// libcuda.so.1 and libnvidia-ml.so.1 of a container given the graphics card (`--gpus`). The guest
// runs natively in the loader's process, so every function goes to the nvcuda.dll or nvml.dll of
// Windows there, through a system call of Elfo that only changes the calling convention: the
// structures and handles are the same on both sides, and the card's memory is already in the
// program's address space. A function needs no signature for that: its registers and the words
// of its stack go along. Only the ones that take a float or a callback are written out.
//
// Built by build.ps1 with no libc linked in, once as CUDA and once with NVML defined.
#define _GNU_SOURCE
#include <stddef.h>
#include <stdint.h>

#define EXPORT __attribute__((visibility("default")))

#define ELFO_GPU 0x454c4601L
enum { CALL = 1, LOOKUP = 2, SETENV = 3, THUNK = 4, WAIT = 5, DONE = 6, IS_CODE = 7 };

static long elfo(long op, long a, long b) {
    long ret;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(ELFO_GPU), "D"(op), "S"(a), "d"(b)
                     : "rcx", "r11", "memory");
    return ret;
}

#ifdef NVML
#define LIBRARY 1
// NVML_ERROR_FUNCTION_NOT_FOUND
#define MISSING 13
#define NAMES "nvml_names.h"
#else
#define LIBRARY 0
// CUDA_ERROR_NOT_SUPPORTED
#define MISSING 801
#define NAMES "cuda_names.h"
#endif

// ---- The names and their Windows functions ----

enum {
#define STUB(name, id) ID_##name,
#define BY_HAND(name, id) ID_##name,
#include NAMES
#undef STUB
#undef BY_HAND
    FUNCTIONS
};

static const char *const names[FUNCTIONS] = {
#define STUB(name, id) #name,
#define BY_HAND(name, id) #name,
#include NAMES
#undef STUB
#undef BY_HAND
};

static void *found[FUNCTIONS];

static void *host(int id) {
    void *f = __atomic_load_n(&found[id], __ATOMIC_RELAXED);
    if (!f) {
        f = (void *)elfo(LOOKUP, LIBRARY, (long)names[id]);
        __atomic_store_n(&found[id], f, __ATOMIC_RELAXED);
    }
    return f;
}

static int call(void *f, const uint64_t *a) { return (int)elfo(CALL, (long)f, (long)a); }

__attribute__((used)) static int dispatch(int id, const uint64_t *a) {
    void *f = host(id);
    return f ? call(f, a) : MISSING;
}

__attribute__((used)) static int dispatch_address(void *f, const uint64_t *a) { return call(f, a); }

// The six registers and ten words of the stack become the array of arguments.
__asm__(".text\n"
        ".macro elfo_arguments target\n"
        "  push %rbp\n"
        "  mov %rsp, %rbp\n"
        "  sub $128, %rsp\n"
        "  mov %rdi, 0(%rsp)\n"
        "  mov %rsi, 8(%rsp)\n"
        "  mov %rdx, 16(%rsp)\n"
        "  mov %rcx, 24(%rsp)\n"
        "  mov %r8, 32(%rsp)\n"
        "  mov %r9, 40(%rsp)\n"
        "  .irp i,0,1,2,3,4,5,6,7,8,9\n"
        "  mov 16+8*\\i(%rbp), %r10\n"
        "  mov %r10, 48+8*\\i(%rsp)\n"
        "  .endr\n"
        "  mov %rax, %rdi\n"
        "  mov %rsp, %rsi\n"
        "  call \\target\n"
        "  leave\n"
        "  ret\n"
        ".endm\n"
        "elfo_by_name: elfo_arguments dispatch\n"
        "elfo_by_address: elfo_arguments dispatch_address\n");

#define STUB(name, id)                                                                         \
    __asm__(".globl " #name "\n.type " #name ",@function\n" #name ":\n  mov $" #id ", %eax\n"  \
            "  jmp elfo_by_name\n");
#define BY_HAND(name, id)
#include NAMES
#undef STUB
#undef BY_HAND

#define ARGS(...) ((const uint64_t[16]){__VA_ARGS__})
#define BY_NAME(name, ...)                                                                     \
    (host(ID_##name) ? call(host(ID_##name), ARGS(__VA_ARGS__)) : MISSING)

#ifdef NVML

// The processes on the card are those of Windows, which a container does not see: it has its
// own process namespace, and there NVML lists none.
#define NO_PROCESSES(name)                                                                     \
    EXPORT int name(void *device, unsigned *count, void *infos) {                              \
        int r = BY_NAME(name, (uint64_t)device, (uint64_t)count, (uint64_t)infos);             \
        if (count && (r == 0 || r == 7 /* NVML_ERROR_INSUFFICIENT_SIZE */)) {                  \
            *count = 0;                                                                        \
            r = 0;                                                                             \
        }                                                                                      \
        return r;                                                                              \
    }
NO_PROCESSES(nvmlDeviceGetComputeRunningProcesses)
NO_PROCESSES(nvmlDeviceGetComputeRunningProcesses_v2)
NO_PROCESSES(nvmlDeviceGetComputeRunningProcesses_v3)
NO_PROCESSES(nvmlDeviceGetGraphicsRunningProcesses)
NO_PROCESSES(nvmlDeviceGetGraphicsRunningProcesses_v2)
NO_PROCESSES(nvmlDeviceGetGraphicsRunningProcesses_v3)
NO_PROCESSES(nvmlDeviceGetMPSComputeRunningProcesses)
NO_PROCESSES(nvmlDeviceGetMPSComputeRunningProcesses_v2)
NO_PROCESSES(nvmlDeviceGetMPSComputeRunningProcesses_v3)

// NVML_ERROR_NOT_FOUND
EXPORT int nvmlDeviceGetProcessUtilization(void *device, void *utilization, unsigned *count,
                                           unsigned long long since) {
    if (count) *count = 0;
    return 6;
}

EXPORT int nvmlSystemGetProcessName(unsigned pid, char *name, unsigned length) { return 6; }

#else

#include <pthread.h>

extern char **environ;

// CUDA_VISIBLE_DEVICES and the like are read by the driver from the environment of Windows.
static int starts(const char *s, const char *prefix) {
    while (*prefix)
        if (*s++ != *prefix++) return 0;
    return 1;
}

EXPORT int cuInit(unsigned flags) {
    for (char **e = environ; e && *e; e++)
        if (starts(*e, "CUDA_")) elfo(SETENV, (long)*e, 0);
    return BY_NAME(cuInit, flags);
}

static uint64_t bits(float f) {
    union {
        float f;
        uint32_t u;
    } b = {f};
    return b.u;
}

EXPORT int cuTexRefSetMipmapLevelBias(void *ref, float bias) {
    return BY_NAME(cuTexRefSetMipmapLevelBias, (uint64_t)ref, bits(bias));
}

EXPORT int cuTexRefSetMipmapLevelClamp(void *ref, float low, float high) {
    return BY_NAME(cuTexRefSetMipmapLevelClamp, (uint64_t)ref, bits(low), bits(high));
}

// ---- Callbacks ----

// The driver calls back on a thread of its own, which has nothing a program's code needs. The
// thunk it is given hands the call to a thread of the program and waits for it to return.
struct callback {
    uint64_t function, a[4];
};

static void *callbacks(void *unused) {
    for (;;) {
        struct callback c;
        long ticket = elfo(WAIT, (long)&c, 0);
        if (ticket <= 0) continue;
        ((void (*)(uint64_t, uint64_t, uint64_t, uint64_t))c.function)(c.a[0], c.a[1], c.a[2],
                                                                      c.a[3]);
        elfo(DONE, ticket, 0);
    }
    return unused;
}

#pragma weak pthread_create
#pragma weak pthread_detach

static uint64_t thunk(const void *function) {
    static int started;
    if (!function) return 0;
    if (!__atomic_exchange_n(&started, 1, __ATOMIC_ACQ_REL)) {
        pthread_t t;
        if (!pthread_create || pthread_create(&t, 0, callbacks, 0)) {
            __atomic_store_n(&started, 0, __ATOMIC_RELEASE);
            return 0;
        }
        pthread_detach(t);
    }
    return (uint64_t)elfo(THUNK, (long)function, 0);
}

// CUDA_ERROR_OPERATING_SYSTEM
#define NO_THREAD 304

#define STREAM_CALLBACK(name)                                                                  \
    EXPORT int name(void *stream, const void *function, void *data, unsigned flags) {          \
        uint64_t t = thunk(function);                                                          \
        if (function && !t) return NO_THREAD;                                                  \
        return BY_NAME(name, (uint64_t)stream, t, (uint64_t)data, flags);                      \
    }
STREAM_CALLBACK(cuStreamAddCallback)
STREAM_CALLBACK(cuStreamAddCallback_ptsz)

#define HOST_FUNCTION(name)                                                                    \
    EXPORT int name(void *stream, const void *function, void *data) {                          \
        uint64_t t = thunk(function);                                                          \
        if (function && !t) return NO_THREAD;                                                  \
        return BY_NAME(name, (uint64_t)stream, t, (uint64_t)data);                             \
    }
HOST_FUNCTION(cuLaunchHostFunc)
HOST_FUNCTION(cuLaunchHostFunc_ptsz)

// CUDA_HOST_NODE_PARAMS
struct host_node {
    uint64_t function;
    void *data;
};

static struct host_node wrapped(const struct host_node *p) {
    return (struct host_node){thunk((const void *)p->function), p->data};
}

EXPORT int cuGraphAddHostNode(void *node, void *graph, const void *dependencies, size_t count,
                              const struct host_node *p) {
    if (!p) return BY_NAME(cuGraphAddHostNode, (uint64_t)node, (uint64_t)graph,
                           (uint64_t)dependencies, count, 0);
    struct host_node w = wrapped(p);
    return BY_NAME(cuGraphAddHostNode, (uint64_t)node, (uint64_t)graph, (uint64_t)dependencies,
                   count, (uint64_t)&w);
}

EXPORT int cuGraphHostNodeSetParams(void *node, const struct host_node *p) {
    if (!p) return BY_NAME(cuGraphHostNodeSetParams, (uint64_t)node, 0);
    struct host_node w = wrapped(p);
    return BY_NAME(cuGraphHostNodeSetParams, (uint64_t)node, (uint64_t)&w);
}

EXPORT int cuGraphExecHostNodeSetParams(void *exec, void *node, const struct host_node *p) {
    if (!p) return BY_NAME(cuGraphExecHostNodeSetParams, (uint64_t)exec, (uint64_t)node, 0);
    struct host_node w = wrapped(p);
    return BY_NAME(cuGraphExecHostNodeSetParams, (uint64_t)exec, (uint64_t)node, (uint64_t)&w);
}

EXPORT int cuDeviceRegisterAsyncNotification(int device, const void *function, void *data,
                                             void *handle) {
    uint64_t t = thunk(function);
    if (function && !t) return NO_THREAD;
    return BY_NAME(cuDeviceRegisterAsyncNotification, (uint64_t)device, t, (uint64_t)data,
                   (uint64_t)handle);
}

EXPORT int cuLogsRegisterCallback(const void *function, void *data, void *handle) {
    uint64_t t = thunk(function);
    if (function && !t) return NO_THREAD;
    return BY_NAME(cuLogsRegisterCallback, t, (uint64_t)data, (uint64_t)handle);
}

// ---- Functions handed out at run time ----

// A stub that takes the calls of the program to the Windows function `target`.
struct stub {
    void *target;
    unsigned char *code;
};

#define STUB_SIZE 32
#define STUBS 4096

static struct stub made[STUBS];
static unsigned count;
static unsigned char *room;
static int lock;

static long map_code(size_t size) {
    long ret;
    register long r10 __asm__("r10") = 0x22; // MAP_PRIVATE | MAP_ANONYMOUS
    register long r8 __asm__("r8") = -1;
    register long r9 __asm__("r9") = 0;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(9), "D"(0), "S"(size), "d"(7), "r"(r10), "r"(r8), "r"(r9)
                     : "rcx", "r11", "memory");
    return ret;
}

extern void elfo_by_address(void) __asm__("elfo_by_address");

static void *stub_for(void *target) {
    while (__atomic_exchange_n(&lock, 1, __ATOMIC_ACQUIRE)) {
    }
    void *code = 0;
    for (unsigned i = 0; i < count && !code; i++)
        if (made[i].target == target) code = made[i].code;
    if (!code && !room) {
        long r = map_code(STUB_SIZE * STUBS);
        if (r > 0) room = (unsigned char *)r;
    }
    if (!code && room && count < STUBS) {
        unsigned char *c = room + STUB_SIZE * count;
        uint64_t to = (uint64_t)&elfo_by_address;
        // movabs rax, target; movabs r11, to; jmp r11
        c[0] = 0x48, c[1] = 0xb8;
        for (int i = 0; i < 8; i++) c[2 + i] = (unsigned char)((uint64_t)target >> (8 * i));
        c[10] = 0x49, c[11] = 0xbb;
        for (int i = 0; i < 8; i++) c[12 + i] = (unsigned char)(to >> (8 * i));
        c[20] = 0x41, c[21] = 0xff, c[22] = 0xe3;
        made[count++] = (struct stub){target, c};
        code = c;
    }
    __atomic_store_n(&lock, 0, __ATOMIC_RELEASE);
    return code;
}

// The table of cudart's context storage: its first function takes a destructor, which the
// driver would call on a thread of its own. Without one, what was stored lasts as long as the
// process.
static const unsigned char context_storage[16] = {0xc6, 0x93, 0x33, 0x6e, 0x11, 0x21, 0xdf, 0x11,
                                                  0xa8, 0xc3, 0x68, 0xf3, 0x55, 0xd8, 0x95, 0x93};
static void *storage_put;

EXPORT int elfo_storage_put(void *context, void *key, void *value, void *destructor) {
    return call(storage_put, ARGS((uint64_t)context, (uint64_t)key, (uint64_t)value, 0));
}

#define TABLES 64
#define ENTRIES 512

struct table {
    const void *windows;
    uint64_t entries[ENTRIES];
};

static struct table tables[TABLES];
static unsigned table_count;

// The tables cudart and others use: an array of Windows functions, after its size in bytes or
// up to a null. What is code gets a stub; the rest is kept.
EXPORT int cuGetExportTable(const void **table, const void *id) {
    int r = BY_NAME(cuGetExportTable, (uint64_t)table, (uint64_t)id);
    if (r || !table || !*table) return r;
    const uint64_t *from = *table;
    for (unsigned i = 0; i < table_count; i++)
        if (tables[i].windows == from) {
            *table = tables[i].entries;
            return 0;
        }
    if (table_count == TABLES) return MISSING;
    struct table *t = &tables[table_count];
    int sized = from[0] >= 8 && from[0] <= 8 * ENTRIES && from[0] % 8 == 0;
    size_t n = sized ? from[0] / 8 : ENTRIES;
    int is_storage = 1;
    for (int i = 0; i < 16; i++) is_storage &= ((const unsigned char *)id)[i] == context_storage[i];
    for (size_t i = 0; i < n; i++) {
        uint64_t v = from[i];
        if (!sized && !v && i) break;
        t->entries[i] = v;
        if (v && elfo(IS_CODE, (long)v, 0) == 1) {
            if (is_storage && !storage_put) {
                storage_put = (void *)v;
                t->entries[i] = (uint64_t)&elfo_storage_put;
            } else {
                t->entries[i] = (uint64_t)stub_for((void *)v);
            }
        }
    }
    t->windows = from;
    table_count++;
    *table = t->entries;
    return 0;
}

static int same(const char *a, const char *b) {
    while (*a && *a == *b) a++, b++;
    return *a == *b;
}

// The names whose function here is not the driver's: the address of ours.
static void *written(const char *name, int version) {
    static const struct {
        const char *name;
        void *function;
    } ours[] = {
        {"cuInit", (void *)cuInit},
        {"cuGetExportTable", (void *)cuGetExportTable},
        {"cuTexRefSetMipmapLevelBias", (void *)cuTexRefSetMipmapLevelBias},
        {"cuTexRefSetMipmapLevelClamp", (void *)cuTexRefSetMipmapLevelClamp},
        {"cuStreamAddCallback", (void *)cuStreamAddCallback},
        {"cuLaunchHostFunc", (void *)cuLaunchHostFunc},
        {"cuGraphAddHostNode", (void *)cuGraphAddHostNode},
        {"cuGraphHostNodeSetParams", (void *)cuGraphHostNodeSetParams},
        {"cuGraphExecHostNodeSetParams", (void *)cuGraphExecHostNodeSetParams},
        {"cuDeviceRegisterAsyncNotification", (void *)cuDeviceRegisterAsyncNotification},
        {"cuLogsRegisterCallback", (void *)cuLogsRegisterCallback},
    };
    for (size_t i = 0; i < sizeof ours / sizeof ours[0]; i++)
        if (same(ours[i].name, name)) return ours[i].function;
    return 0;
}

EXPORT int cuGetProcAddress(const char *symbol, void **function, int version, uint64_t flags);

// The driver knows which version of a function a program of `version` means; its answer is
// wrapped, unless the function is one written here.
static int address(int r, const char *symbol, void **function, int version) {
    if (r || !function || !*function) return r;
    void *ours = written(symbol, version);
    if (same(symbol, "cuGetProcAddress"))
        ours = (void *)cuGetProcAddress;
    *function = ours ? ours : stub_for(*function);
    return *function ? 0 : MISSING;
}

EXPORT int cuGetProcAddress(const char *symbol, void **function, int version, uint64_t flags) {
    int r = BY_NAME(cuGetProcAddress, (uint64_t)symbol, (uint64_t)function, (uint64_t)version,
                    flags);
    return address(r, symbol, function, version);
}

EXPORT int cuGetProcAddress_v2(const char *symbol, void **function, int version, uint64_t flags,
                               void *status) {
    int r = BY_NAME(cuGetProcAddress_v2, (uint64_t)symbol, (uint64_t)function, (uint64_t)version,
                    flags, (uint64_t)status);
    return address(r, symbol, function, version);
}

#endif
