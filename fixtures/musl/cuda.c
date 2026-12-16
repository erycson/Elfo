// CUDA through the driver API, in a `--gpus` container: memory of the card, a kernel given as PTX,
// the two kinds of callback, a function asked by name, NVML, and a fork after all of it. Built
// dynamically, as the programs that use the card are.
#include <dlfcn.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

// The functions are called without prototypes: their arguments are those of cuda.h.
#pragma clang diagnostic ignored "-Wdeprecated-non-prototype"

typedef unsigned long long devptr;

static const char *ptx = ".version 6.0\n.target sm_50\n.address_size 64\n"
                         ".visible .entry twice(.param .u64 data) {\n"
                         "  .reg .u32 %r<2>;\n  .reg .u64 %p<1>;\n"
                         "  ld.param.u64 %p0, [data];\n"
                         "  ld.global.u32 %r0, [%p0];\n"
                         "  add.u32 %r1, %r0, %r0;\n"
                         "  st.global.u32 [%p0], %r1;\n  ret;\n}\n";

static int calls;
static pthread_t main_thread;

static void host_function(void *p) { calls += *(int *)p + !pthread_equal(pthread_self(), main_thread); }

static void stream_callback(void *stream, int status, void *p) {
    if (status == 0) host_function(p);
}

static void *cuda, *nvml;

#define F(library, name, ...)                                                                  \
    ({                                                                                         \
        int (*f)() = (int (*)())dlsym(library, #name);                                         \
        f ? f(__VA_ARGS__) : -1;                                                               \
    })
#define CU(name, ...)                                                                          \
    do {                                                                                       \
        int r = F(cuda, name, __VA_ARGS__);                                                    \
        if (r) {                                                                               \
            printf("%s %d\n", #name, r);                                                       \
            return 1;                                                                          \
        }                                                                                      \
    } while (0)

int main(void) {
    main_thread = pthread_self();
    cuda = dlopen("libcuda.so.1", RTLD_NOW);
    nvml = dlopen("libnvidia-ml.so.1", RTLD_NOW);
    if (!cuda || !nvml) {
        puts("no library");
        return 2;
    }
    int device = 0, count = 0;
    void *context = 0, *module = 0, *kernel = 0, *stream = 0;
    char name[100] = "";
    CU(cuInit, 0);
    CU(cuDeviceGetCount, &count);
    CU(cuDeviceGet, &device, 0);
    CU(cuDeviceGetName, name, (int)sizeof name, device);
    CU(cuCtxCreate_v2, &context, 0, device);
    devptr memory = 0;
    unsigned value = 21;
    CU(cuMemAlloc_v2, &memory, (size_t)4);
    CU(cuMemcpyHtoD_v2, memory, &value, (size_t)4);
    CU(cuModuleLoadData, &module, ptx);
    CU(cuModuleGetFunction, &kernel, module, "twice");
    CU(cuStreamCreate, &stream, 0);
    void *arguments[] = {&memory};
    CU(cuLaunchKernel, kernel, 1, 1, 1, 1, 1, 1, 0, stream, arguments, (void *)0);
    int one = 1, ten = 10;
    CU(cuLaunchHostFunc, stream, host_function, &one);
    CU(cuStreamAddCallback, stream, stream_callback, &ten, 0);
    CU(cuStreamSynchronize, stream);
    value = 0;
    CU(cuMemcpyDtoH_v2, &value, memory, (size_t)4);
    printf("card %d %s\n", count > 0, name[0] ? "named" : "nameless");
    printf("kernel %u callbacks %d\n", value, calls);

    // A function asked by name, and one of the tables cudart uses.
    void *by_name = 0;
    CU(cuGetProcAddress, "cuDeviceGetCount", &by_name, 12000, (uint64_t)0);
    count = 0;
    int r = ((int (*)(int *))by_name)(&count);
    printf("by name %d %d\n", r, count > 0);
    CU(cuMemFree_v2, memory);

    char card[100] = "";
    unsigned cards = 0, processes = 9;
    void *handle = 0;
    int init = F(nvml, nvmlInit_v2);
    F(nvml, nvmlDeviceGetCount_v2, &cards);
    F(nvml, nvmlDeviceGetHandleByIndex_v2, 0, &handle);
    F(nvml, nvmlDeviceGetName, handle, card, (unsigned)sizeof card);
    int listed = F(nvml, nvmlDeviceGetComputeRunningProcesses_v3, handle, &processes, (void *)0);
    printf("nvml %d %d %d %u %s\n", init, cards > 0, listed, processes, card[0] ? "named" : "nameless");

    fflush(stdout);
    pid_t child = fork();
    if (!child) {
        printf("child %d\n", F(cuda, cuInit, 0));
        fflush(stdout);
        _exit(0);
    }
    int status = 0;
    waitpid(child, &status, 0);
    printf("status %d\n", status);
    return 0;
}
