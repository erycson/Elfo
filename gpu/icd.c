// The Vulkan driver of a container given the graphics card (`--gpus`). The guest runs natively in
// the loader's process, so every call goes to the vulkan-1.dll of Windows there, through a
// system call of Elfo that only changes the calling convention. Vulkan structures are the same on
// both sides, and mapped memory is already in the program's address space.
//
// Dispatchable handles are wrapped (the Linux loader writes its own pointer in them), and the
// window system is implemented here: swapchain images are ordinary images of the card, copied to
// shared memory and given to Wayland or X11 when presented.
//
// Built by build.ps1 with no libc linked in: the functions it needs are those of the program's.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#include <vulkan/vulkan_core.h>
struct wl_display;
struct wl_surface;
#include <vulkan/vulkan_wayland.h>
typedef struct xcb_connection_t xcb_connection_t;
typedef uint32_t xcb_window_t, xcb_visualid_t;
#include <vulkan/vulkan_xcb.h>
typedef struct _XDisplay Display;
typedef unsigned long Window, VisualID;
#include <vulkan/vulkan_xlib.h>

#define EXPORT __attribute__((visibility("default")))
#define COUNT(a) (sizeof(a) / sizeof((a)[0]))

// ---- The calls to Windows ----

#define ELFO_VULKAN 0x454c4601L

static long elfo(long op, long a, long b, long c) {
    long ret;
    register long r10 __asm__("r10") = c;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(ELFO_VULKAN), "D"(op), "S"(a), "d"(b), "r"(r10)
                     : "rcx", "r11", "memory");
    return ret;
}

// Runs the Windows function `f` with up to 16 arguments (a float travels as its bits).
static uint64_t host_call(void *f, const uint64_t *a) {
    return (uint64_t)elfo(1, (long)f, (long)a, 0);
}

static uint64_t float_bits(float f) {
    uint32_t bits;
    memcpy(&bits, &f, sizeof bits);
    return bits;
}

// ---- Handles ----

// ICD_LOADER_MAGIC: the loader replaces it with its dispatch pointer.
#define MAGIC 0x01CDC0DEu

struct handle {
    uintptr_t loader;
    uint64_t real;
    // The Windows function of each command, in the order of `commands`.
    void **fns;
};

static uint64_t real(const void *h) { return h ? ((const struct handle *)h)->real : 0; }

#define FN(h, i) (((const struct handle *)(h))->fns[i])

struct command {
    const char *name;
    // 0 needs no handle, 1 is of the instance, 2 of the device.
    int level;
    PFN_vkVoidFunction function;
};

static void *global_fn(int index);

// The commands written here, declared for the table of thunks.c.
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL h_vkGetInstanceProcAddr(VkInstance, const char *);
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL h_vkGetDeviceProcAddr(VkDevice, const char *);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkCreateInstance(const VkInstanceCreateInfo *, const VkAllocationCallbacks *, VkInstance *);
static VKAPI_ATTR void VKAPI_CALL h_vkDestroyInstance(VkInstance, const VkAllocationCallbacks *);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumeratePhysicalDevices(VkInstance, uint32_t *, VkPhysicalDevice *);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumeratePhysicalDeviceGroups(VkInstance, uint32_t *, VkPhysicalDeviceGroupProperties *);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkCreateDevice(VkPhysicalDevice, const VkDeviceCreateInfo *, const VkAllocationCallbacks *, VkDevice *);
static VKAPI_ATTR void VKAPI_CALL h_vkDestroyDevice(VkDevice, const VkAllocationCallbacks *);
static VKAPI_ATTR void VKAPI_CALL h_vkGetDeviceQueue(VkDevice, uint32_t, uint32_t, VkQueue *);
static VKAPI_ATTR void VKAPI_CALL h_vkGetDeviceQueue2(VkDevice, const VkDeviceQueueInfo2 *, VkQueue *);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkAllocateCommandBuffers(VkDevice, const VkCommandBufferAllocateInfo *, VkCommandBuffer *);
static VKAPI_ATTR void VKAPI_CALL h_vkFreeCommandBuffers(VkDevice, VkCommandPool, uint32_t, const VkCommandBuffer *);
static VKAPI_ATTR void VKAPI_CALL h_vkDestroyCommandPool(VkDevice, VkCommandPool, const VkAllocationCallbacks *);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkQueueSubmit(VkQueue, uint32_t, const VkSubmitInfo *, VkFence);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkQueueSubmit2(VkQueue, uint32_t, const VkSubmitInfo2 *, VkFence);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkQueueWaitIdle(VkQueue);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkQueueBindSparse(VkQueue, uint32_t, const VkBindSparseInfo *, VkFence);
static VKAPI_ATTR void VKAPI_CALL h_vkCmdExecuteCommands(VkCommandBuffer, uint32_t, const VkCommandBuffer *);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumerateInstanceExtensionProperties(const char *, uint32_t *, VkExtensionProperties *);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumerateDeviceExtensionProperties(VkPhysicalDevice, const char *, uint32_t *, VkExtensionProperties *);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumerateInstanceLayerProperties(uint32_t *, VkLayerProperties *);
static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumerateDeviceLayerProperties(VkPhysicalDevice, uint32_t *, VkLayerProperties *);

#include "thunks.c"

static int command_index(const char *name) {
    for (int i = 0; i < COMMANDS; i++)
        if (!strcmp(commands[i].name, name)) return i;
    return -1;
}

static void *gipa(void) {
    static void *f;
    if (!f) f = (void *)elfo(0, 0, 0, 0);
    return f;
}

static void *host_instance_fn(uint64_t instance, const char *name) {
    uint64_t a[16] = {instance, (uint64_t)name};
    return gipa() ? (void *)host_call(gipa(), a) : 0;
}

static void *global_fn(int index) { return host_instance_fn(0, commands[index].name); }

// ---- Instance and physical devices ----

#define MAX_PHYSICAL 16

struct instance {
    struct handle h;
    struct handle physical[MAX_PHYSICAL];
    uint32_t physicals;
};

static struct handle *physical_of(struct instance *i, uint64_t real_device) {
    for (uint32_t k = 0; k < i->physicals; k++)
        if (i->physical[k].real == real_device) return &i->physical[k];
    if (i->physicals == MAX_PHYSICAL) return 0;
    struct handle *p = &i->physical[i->physicals++];
    *p = (struct handle){MAGIC, real_device, i->h.fns};
    return p;
}

// Takes the structures of `types` out of a chain while a call is made; `restore` puts them back.
struct unlinked {
    VkBaseOutStructure *before, *item;
};

static int unlink_from(VkBaseOutStructure *head, const int *types, int n, struct unlinked *out) {
    int count = 0;
    for (VkBaseOutStructure *at = head; at->pNext && count < 8;) {
        int hit = 0;
        for (int k = 0; k < n; k++) hit |= (int)at->pNext->sType == types[k];
        if (hit) {
            out[count++] = (struct unlinked){at, at->pNext};
            at->pNext = at->pNext->pNext;
        } else {
            at = at->pNext;
        }
    }
    return count;
}

static void restore(struct unlinked *u, int count) {
    while (count--) u[count].before->pNext = u[count].item;
}

// The extensions of the window system, which are of this driver.
static const VkExtensionProperties window_extensions[] = {
    {VK_KHR_SURFACE_EXTENSION_NAME, VK_KHR_SURFACE_SPEC_VERSION},
    {VK_KHR_WAYLAND_SURFACE_EXTENSION_NAME, VK_KHR_WAYLAND_SURFACE_SPEC_VERSION},
    {VK_KHR_XCB_SURFACE_EXTENSION_NAME, VK_KHR_XCB_SURFACE_SPEC_VERSION},
    {VK_KHR_XLIB_SURFACE_EXTENSION_NAME, VK_KHR_XLIB_SURFACE_SPEC_VERSION},
    {VK_KHR_GET_SURFACE_CAPABILITIES_2_EXTENSION_NAME, VK_KHR_GET_SURFACE_CAPABILITIES_2_SPEC_VERSION},
};

static int listed(const char *name, const char *const *list, size_t n) {
    for (size_t i = 0; i < n; i++)
        if (!strcmp(name, list[i])) return 1;
    return 0;
}

static VkResult answer_list(const void *from, uint32_t n, size_t size, uint32_t *count, void *out) {
    if (!out) {
        *count = n;
        return VK_SUCCESS;
    }
    uint32_t take = *count < n ? *count : n;
    memcpy(out, from, take * size);
    *count = take;
    return take < n ? VK_INCOMPLETE : VK_SUCCESS;
}

// The driver's extensions that a guest is offered, plus `ours`.
static VkResult offered(VkExtensionProperties *found, uint32_t n, const char *const *allowed,
                        size_t allowed_n, const VkExtensionProperties *ours, size_t ours_n,
                        uint32_t *count, VkExtensionProperties *out) {
    VkExtensionProperties *list = malloc((n + ours_n) * sizeof *list);
    if (!list) return VK_ERROR_OUT_OF_HOST_MEMORY;
    uint32_t kept = 0;
    for (uint32_t i = 0; i < n; i++)
        if (listed(found[i].extensionName, allowed, allowed_n)) list[kept++] = found[i];
    memcpy(list + kept, ours, ours_n * sizeof *list);
    VkResult r = answer_list(list, kept + ours_n, sizeof *list, count, out);
    free(list);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumerateInstanceExtensionProperties(
    const char *layer, uint32_t *count, VkExtensionProperties *out) {
    if (layer) return VK_ERROR_LAYER_NOT_PRESENT;
    void *f = host_instance_fn(0, "vkEnumerateInstanceExtensionProperties");
    if (!f) return VK_ERROR_INITIALIZATION_FAILED;
    uint32_t n = 0;
    uint64_t a[16] = {0, (uint64_t)&n, 0};
    host_call(f, a);
    VkExtensionProperties *found = malloc(n * sizeof *found + 1);
    a[2] = (uint64_t)found;
    host_call(f, a);
    VkResult r = offered(found, n, instance_extensions, COUNT(instance_extensions),
                         window_extensions, COUNT(window_extensions), count, out);
    free(found);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumerateInstanceLayerProperties(uint32_t *count,
                                                                           VkLayerProperties *out) {
    (void)out;
    *count = 0;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumerateDeviceLayerProperties(VkPhysicalDevice p,
                                                                         uint32_t *count,
                                                                         VkLayerProperties *out) {
    (void)p, (void)out;
    *count = 0;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkCreateInstance(const VkInstanceCreateInfo *info,
                                                         const VkAllocationCallbacks *allocator,
                                                         VkInstance *out) {
    (void)allocator;
    void *create = host_instance_fn(0, "vkCreateInstance");
    if (!create) return VK_ERROR_INITIALIZATION_FAILED;
    // VK_KHR_surface of the driver is always on, for the layout of presented images.
    const char **names = malloc((info->enabledExtensionCount + 1) * sizeof *names);
    uint32_t n = 0;
    names[n++] = VK_KHR_SURFACE_EXTENSION_NAME;
    for (uint32_t i = 0; i < info->enabledExtensionCount; i++)
        if (listed(info->ppEnabledExtensionNames[i], instance_extensions, COUNT(instance_extensions)))
            names[n++] = info->ppEnabledExtensionNames[i];
    VkInstanceCreateInfo copy = *info;
    copy.enabledExtensionCount = n;
    copy.ppEnabledExtensionNames = names;
    copy.enabledLayerCount = 0;
    // Callbacks and what the loader of the guest added for itself.
    static const int drop[] = {
        VK_STRUCTURE_TYPE_DEBUG_REPORT_CALLBACK_CREATE_INFO_EXT,
        VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT,
        VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO,
    };
    struct unlinked u[8];
    int unlinked = unlink_from((VkBaseOutStructure *)&copy, drop, COUNT(drop), u);
    uint64_t real_instance = 0;
    uint64_t a[16] = {(uint64_t)&copy, 0, (uint64_t)&real_instance};
    VkResult r = (VkResult)host_call(create, a);
    restore(u, unlinked);
    free(names);
    if (r != VK_SUCCESS) return r;

    struct instance *i = calloc(1, sizeof *i);
    void **fns = calloc(COMMANDS, sizeof *fns);
    for (int k = 0; k < COMMANDS; k++) fns[k] = host_instance_fn(real_instance, commands[k].name);
    i->h = (struct handle){MAGIC, real_instance, fns};
    *out = (VkInstance)i;
    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL h_vkDestroyInstance(VkInstance instance,
                                                      const VkAllocationCallbacks *allocator) {
    (void)allocator;
    if (!instance) return;
    struct instance *i = (struct instance *)instance;
    uint64_t a[16] = {i->h.real};
    host_call(i->h.fns[command_index("vkDestroyInstance")], a);
    free(i->h.fns);
    free(i);
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumeratePhysicalDevices(VkInstance instance,
                                                                   uint32_t *count,
                                                                   VkPhysicalDevice *out) {
    struct instance *i = (struct instance *)instance;
    uint64_t found[MAX_PHYSICAL];
    uint32_t n = MAX_PHYSICAL;
    uint64_t a[16] = {i->h.real, (uint64_t)&n, (uint64_t)found};
    VkResult r = (VkResult)host_call(i->h.fns[command_index("vkEnumeratePhysicalDevices")], a);
    if (r < 0) return r;
    VkPhysicalDevice wrapped[MAX_PHYSICAL];
    for (uint32_t k = 0; k < n; k++) wrapped[k] = (VkPhysicalDevice)physical_of(i, found[k]);
    return answer_list(wrapped, n, sizeof *wrapped, count, out);
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumeratePhysicalDeviceGroups(
    VkInstance instance, uint32_t *count, VkPhysicalDeviceGroupProperties *out) {
    struct instance *i = (struct instance *)instance;
    void *f = i->h.fns[command_index("vkEnumeratePhysicalDeviceGroups")];
    if (!f) f = i->h.fns[command_index("vkEnumeratePhysicalDeviceGroupsKHR")];
    uint64_t a[16] = {i->h.real, (uint64_t)count, (uint64_t)out};
    VkResult r = (VkResult)host_call(f, a);
    if (r >= 0 && out)
        for (uint32_t g = 0; g < *count; g++)
            for (uint32_t k = 0; k < out[g].physicalDeviceCount; k++)
                out[g].physicalDevices[k] = (VkPhysicalDevice)physical_of(
                    i, (uint64_t)out[g].physicalDevices[k]);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkEnumerateDeviceExtensionProperties(
    VkPhysicalDevice physical, const char *layer, uint32_t *count, VkExtensionProperties *out) {
    if (layer) return VK_ERROR_LAYER_NOT_PRESENT;
    void *f = FN(physical, command_index("vkEnumerateDeviceExtensionProperties"));
    uint32_t n = 0;
    uint64_t a[16] = {real(physical), 0, (uint64_t)&n, 0};
    host_call(f, a);
    VkExtensionProperties *found = malloc(n * sizeof *found + 1);
    a[3] = (uint64_t)found;
    host_call(f, a);
    static const VkExtensionProperties swapchain = {VK_KHR_SWAPCHAIN_EXTENSION_NAME,
                                                    VK_KHR_SWAPCHAIN_SPEC_VERSION};
    VkResult r = offered(found, n, device_extensions, COUNT(device_extensions), &swapchain, 1,
                         count, out);
    free(found);
    return r;
}

// ---- Devices, queues and command buffers ----

#define MAX_QUEUES 64

struct buffer {
    struct handle h;
    uint64_t pool;
    struct buffer *next;
};

struct device {
    struct handle h;
    VkPhysicalDevice physical;
    struct handle queues[MAX_QUEUES];
    uint32_t queue_family[MAX_QUEUES];
    uint32_t queue_count;
    uint32_t first_family;
    struct buffer *buffers;
};

// Guards the queues (this driver submits to them too) and the lists above.
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;

static VKAPI_ATTR VkResult VKAPI_CALL h_vkCreateDevice(VkPhysicalDevice physical,
                                                       const VkDeviceCreateInfo *info,
                                                       const VkAllocationCallbacks *allocator,
                                                       VkDevice *out) {
    (void)allocator;
    VkDeviceCreateInfo copy = *info;
    copy.enabledLayerCount = 0;
    static const int drop[] = {
        VK_STRUCTURE_TYPE_DEVICE_DEVICE_MEMORY_REPORT_CREATE_INFO_EXT,
        VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
    };
    struct unlinked u[8];
    int unlinked = unlink_from((VkBaseOutStructure *)&copy, drop, COUNT(drop), u);
    // The physical devices of a group are handles of this driver.
    VkDeviceGroupDeviceCreateInfo *group = 0;
    const VkPhysicalDevice *kept = 0;
    VkPhysicalDevice reals[MAX_PHYSICAL];
    for (VkBaseOutStructure *at = (VkBaseOutStructure *)copy.pNext; at; at = at->pNext)
        if (at->sType == VK_STRUCTURE_TYPE_DEVICE_GROUP_DEVICE_CREATE_INFO) {
            group = (VkDeviceGroupDeviceCreateInfo *)at;
            kept = group->pPhysicalDevices;
            for (uint32_t k = 0; k < group->physicalDeviceCount && k < MAX_PHYSICAL; k++)
                reals[k] = (VkPhysicalDevice)real(kept[k]);
            group->pPhysicalDevices = reals;
        }
    uint64_t real_device = 0;
    uint64_t a[16] = {real(physical), (uint64_t)&copy, 0, (uint64_t)&real_device};
    VkResult r = (VkResult)host_call(FN(physical, command_index("vkCreateDevice")), a);
    if (group) group->pPhysicalDevices = kept;
    restore(u, unlinked);
    if (r != VK_SUCCESS) return r;

    struct device *d = calloc(1, sizeof *d);
    void **fns = calloc(COMMANDS, sizeof *fns);
    void *gdpa = FN(physical, command_index("vkGetDeviceProcAddr"));
    for (int k = 0; k < COMMANDS; k++) {
        if (commands[k].level != 2) continue;
        uint64_t q[16] = {real_device, (uint64_t)commands[k].name};
        fns[k] = (void *)host_call(gdpa, q);
    }
    d->h = (struct handle){MAGIC, real_device, fns};
    d->physical = physical;
    d->first_family = info->queueCreateInfoCount ? info->pQueueCreateInfos[0].queueFamilyIndex : 0;
    *out = (VkDevice)d;
    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL h_vkDestroyDevice(VkDevice device,
                                                    const VkAllocationCallbacks *allocator) {
    (void)allocator;
    if (!device) return;
    struct device *d = (struct device *)device;
    uint64_t a[16] = {d->h.real};
    host_call(d->h.fns[command_index("vkDestroyDevice")], a);
    while (d->buffers) {
        struct buffer *b = d->buffers;
        d->buffers = b->next;
        free(b);
    }
    free(d->h.fns);
    free(d);
}

static VkQueue queue_of(struct device *d, uint64_t real_queue, uint32_t family) {
    pthread_mutex_lock(&lock);
    struct handle *q = 0;
    for (uint32_t k = 0; k < d->queue_count; k++)
        if (d->queues[k].real == real_queue) q = &d->queues[k];
    if (!q && real_queue && d->queue_count < MAX_QUEUES) {
        d->queue_family[d->queue_count] = family;
        q = &d->queues[d->queue_count++];
        *q = (struct handle){MAGIC, real_queue, d->h.fns};
    }
    pthread_mutex_unlock(&lock);
    return (VkQueue)q;
}

static VKAPI_ATTR void VKAPI_CALL h_vkGetDeviceQueue(VkDevice device, uint32_t family,
                                                     uint32_t index, VkQueue *out) {
    uint64_t q = 0;
    uint64_t a[16] = {real(device), family, index, (uint64_t)&q};
    host_call(FN(device, command_index("vkGetDeviceQueue")), a);
    *out = queue_of((struct device *)device, q, family);
}

static VKAPI_ATTR void VKAPI_CALL h_vkGetDeviceQueue2(VkDevice device,
                                                      const VkDeviceQueueInfo2 *info, VkQueue *out) {
    uint64_t q = 0;
    uint64_t a[16] = {real(device), (uint64_t)info, (uint64_t)&q};
    host_call(FN(device, command_index("vkGetDeviceQueue2")), a);
    *out = queue_of((struct device *)device, q, info->queueFamilyIndex);
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkAllocateCommandBuffers(
    VkDevice device, const VkCommandBufferAllocateInfo *info, VkCommandBuffer *out) {
    struct device *d = (struct device *)device;
    uint64_t a[16] = {d->h.real, (uint64_t)info, (uint64_t)out};
    VkResult r = (VkResult)host_call(FN(device, command_index("vkAllocateCommandBuffers")), a);
    if (r != VK_SUCCESS) return r;
    pthread_mutex_lock(&lock);
    for (uint32_t k = 0; k < info->commandBufferCount; k++) {
        struct buffer *b = malloc(sizeof *b);
        b->h = (struct handle){MAGIC, (uint64_t)out[k], d->h.fns};
        b->pool = (uint64_t)info->commandPool;
        b->next = d->buffers;
        d->buffers = b;
        out[k] = (VkCommandBuffer)b;
    }
    pthread_mutex_unlock(&lock);
    return VK_SUCCESS;
}

// Forgets the buffers of `pool`, or the one buffer `only`.
static void forget(struct device *d, uint64_t pool, const void *only) {
    pthread_mutex_lock(&lock);
    for (struct buffer **at = &d->buffers; *at;) {
        struct buffer *b = *at;
        if (only ? (const void *)b == only : b->pool == pool) {
            *at = b->next;
            free(b);
        } else {
            at = &b->next;
        }
    }
    pthread_mutex_unlock(&lock);
}

static VKAPI_ATTR void VKAPI_CALL h_vkFreeCommandBuffers(VkDevice device, VkCommandPool pool,
                                                         uint32_t count,
                                                         const VkCommandBuffer *buffers) {
    uint64_t *reals = malloc(count * sizeof *reals + 1);
    for (uint32_t k = 0; k < count; k++) reals[k] = real(buffers[k]);
    uint64_t a[16] = {real(device), (uint64_t)pool, count, (uint64_t)reals};
    host_call(FN(device, command_index("vkFreeCommandBuffers")), a);
    free(reals);
    for (uint32_t k = 0; k < count; k++)
        if (buffers[k]) forget((struct device *)device, 0, buffers[k]);
}

static VKAPI_ATTR void VKAPI_CALL h_vkDestroyCommandPool(VkDevice device, VkCommandPool pool,
                                                         const VkAllocationCallbacks *allocator) {
    (void)allocator;
    uint64_t a[16] = {real(device), (uint64_t)pool};
    host_call(FN(device, command_index("vkDestroyCommandPool")), a);
    forget((struct device *)device, (uint64_t)pool, 0);
}

static VKAPI_ATTR void VKAPI_CALL h_vkCmdExecuteCommands(VkCommandBuffer buffer, uint32_t count,
                                                         const VkCommandBuffer *buffers) {
    uint64_t *reals = malloc(count * sizeof *reals + 1);
    for (uint32_t k = 0; k < count; k++) reals[k] = real(buffers[k]);
    uint64_t a[16] = {real(buffer), count, (uint64_t)reals};
    host_call(FN(buffer, command_index("vkCmdExecuteCommands")), a);
    free(reals);
}

static uint64_t submit(VkQueue queue, int command, uint64_t count, uint64_t infos, uint64_t fence) {
    uint64_t a[16] = {real(queue), count, infos, fence};
    pthread_mutex_lock(&lock);
    uint64_t r = host_call(FN(queue, command), a);
    pthread_mutex_unlock(&lock);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkQueueSubmit(VkQueue queue, uint32_t count,
                                                      const VkSubmitInfo *infos, VkFence fence) {
    size_t total = 0;
    for (uint32_t i = 0; i < count; i++) total += infos[i].commandBufferCount;
    VkSubmitInfo *copy = malloc(count * sizeof *copy + total * sizeof(uint64_t) + 1);
    uint64_t *reals = (uint64_t *)(copy + count);
    for (uint32_t i = 0; i < count; i++) {
        copy[i] = infos[i];
        copy[i].pCommandBuffers = (const VkCommandBuffer *)reals;
        for (uint32_t k = 0; k < infos[i].commandBufferCount; k++)
            *reals++ = real(infos[i].pCommandBuffers[k]);
    }
    static int index = -1;
    if (index < 0) index = command_index("vkQueueSubmit");
    VkResult r = (VkResult)submit(queue, index, count, (uint64_t)copy, (uint64_t)fence);
    free(copy);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkQueueSubmit2(VkQueue queue, uint32_t count,
                                                       const VkSubmitInfo2 *infos, VkFence fence) {
    size_t total = 0;
    for (uint32_t i = 0; i < count; i++) total += infos[i].commandBufferInfoCount;
    VkSubmitInfo2 *copy = malloc(count * sizeof *copy + total * sizeof(VkCommandBufferSubmitInfo) + 1);
    VkCommandBufferSubmitInfo *out = (VkCommandBufferSubmitInfo *)(copy + count);
    for (uint32_t i = 0; i < count; i++) {
        copy[i] = infos[i];
        copy[i].pCommandBufferInfos = out;
        for (uint32_t k = 0; k < infos[i].commandBufferInfoCount; k++, out++) {
            *out = infos[i].pCommandBufferInfos[k];
            out->commandBuffer = (VkCommandBuffer)real(out->commandBuffer);
        }
    }
    int index = command_index("vkQueueSubmit2");
    if (!FN(queue, index)) index = command_index("vkQueueSubmit2KHR");
    VkResult r = (VkResult)submit(queue, index, count, (uint64_t)copy, (uint64_t)fence);
    free(copy);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkQueueWaitIdle(VkQueue queue) {
    uint64_t a[16] = {real(queue)};
    pthread_mutex_lock(&lock);
    VkResult r = (VkResult)host_call(FN(queue, command_index("vkQueueWaitIdle")), a);
    pthread_mutex_unlock(&lock);
    return r;
}

static VKAPI_ATTR VkResult VKAPI_CALL h_vkQueueBindSparse(VkQueue queue, uint32_t count,
                                                          const VkBindSparseInfo *infos,
                                                          VkFence fence) {
    return (VkResult)submit(queue, command_index("vkQueueBindSparse"), count, (uint64_t)infos,
                            (uint64_t)fence);
}

#include "wsi.c"

// ---- Entry points ----

static PFN_vkVoidFunction find(const char *name, void **fns) {
    for (size_t k = 0; k < COUNT(window_commands); k++)
        if (!strcmp(window_commands[k].name, name)) return window_commands[k].function;
    int i = command_index(name);
    if (i < 0 || (fns && !fns[i])) return 0;
    return commands[i].function;
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL h_vkGetInstanceProcAddr(VkInstance instance,
                                                                        const char *name) {
    if (!instance) {
        static const char *const global[] = {
            "vkCreateInstance", "vkEnumerateInstanceExtensionProperties",
            "vkEnumerateInstanceLayerProperties", "vkEnumerateInstanceVersion",
            "vkGetInstanceProcAddr",
        };
        return listed(name, global, COUNT(global)) ? find(name, 0) : 0;
    }
    // The instance has no pointer for itself or for the function that finds the pointers.
    if (!strcmp(name, "vkGetInstanceProcAddr")) return (PFN_vkVoidFunction)h_vkGetInstanceProcAddr;
    return find(name, ((struct handle *)instance)->fns);
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL h_vkGetDeviceProcAddr(VkDevice device,
                                                                      const char *name) {
    for (size_t k = 0; k < COUNT(window_commands); k++)
        if (!strcmp(window_commands[k].name, name))
            return window_commands[k].level == 2 ? window_commands[k].function : 0;
    int i = command_index(name);
    if (i < 0 || commands[i].level != 2 || !FN(device, i)) return 0;
    return commands[i].function;
}

EXPORT VKAPI_ATTR VkResult VKAPI_CALL vk_icdNegotiateLoaderICDInterfaceVersion(uint32_t *version) {
    if (*version > 5) *version = 5;
    return VK_SUCCESS;
}

EXPORT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vk_icdGetInstanceProcAddr(VkInstance instance,
                                                                          const char *name) {
    return h_vkGetInstanceProcAddr(instance, name);
}

EXPORT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vk_icdGetPhysicalDeviceProcAddr(VkInstance instance,
                                                                                const char *name) {
    PFN_vkVoidFunction f = h_vkGetInstanceProcAddr(instance, name);
    int i = command_index(name);
    int physical = strstr(name, "PhysicalDevice") != 0 || (i >= 0 && commands[i].level == 1);
    return physical ? f : 0;
}
