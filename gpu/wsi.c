// The window system of the driver (included by icd.c): surfaces and swapchains of Wayland, XCB
// and Xlib. A swapchain image is an ordinary image of the card; presenting copies it to memory the
// program's side reads and gives that to the compositor or the X server.

#define MAX_IMAGES 8
#define MAX_FAMILIES 8

enum { WAYLAND, XCB, XLIB };

// ---- libwayland-client and libxcb, taken from the program ----

struct wl_proxy;
struct wl_event_queue;
struct wl_interface;

static struct {
    int (*fd)(struct wl_display *);
    struct wl_event_queue *(*create_queue)(struct wl_display *);
    void (*queue_destroy)(struct wl_event_queue *);
    void *(*create_wrapper)(void *);
    void (*wrapper_destroy)(void *);
    void (*set_queue)(struct wl_proxy *, struct wl_event_queue *);
    struct wl_proxy *(*marshal)(struct wl_proxy *, uint32_t, const struct wl_interface *, uint32_t,
                                uint32_t, ...);
    int (*add_listener)(struct wl_proxy *, void (**)(void), void *);
    int (*roundtrip)(struct wl_display *, struct wl_event_queue *);
    int (*dispatch_pending)(struct wl_display *, struct wl_event_queue *);
    int (*prepare_read)(struct wl_display *, struct wl_event_queue *);
    int (*read_events)(struct wl_display *);
    void (*cancel_read)(struct wl_display *);
    int (*flush)(struct wl_display *);
    void (*destroy)(struct wl_proxy *);
    uint32_t (*version)(struct wl_proxy *);
    const struct wl_interface *registry, *shm, *shm_pool, *buffer, *callback;
    int ready;
} wl;

typedef struct {
    unsigned int sequence;
} xcb_cookie;

struct geometry {
    uint8_t type, depth;
    uint16_t sequence;
    uint32_t length, root;
    int16_t x, y;
    uint16_t width, height, border, pad;
};

static struct {
    uint32_t (*generate_id)(xcb_connection_t *);
    xcb_cookie (*create_gc)(xcb_connection_t *, uint32_t, uint32_t, uint32_t, const void *);
    xcb_cookie (*free_gc)(xcb_connection_t *, uint32_t);
    xcb_cookie (*put_image)(xcb_connection_t *, uint8_t, uint32_t, uint32_t, uint16_t, uint16_t,
                            int16_t, int16_t, uint8_t, uint8_t, uint32_t, const uint8_t *);
    xcb_cookie (*get_geometry)(xcb_connection_t *, uint32_t);
    struct geometry *(*geometry_reply)(xcb_connection_t *, xcb_cookie, void **);
    uint32_t (*maximum_request)(xcb_connection_t *);
    int (*flush)(xcb_connection_t *);
    xcb_connection_t *(*of_display)(Display *);
    int ready;
} xcb;

static void *symbol(void *library, const char *name, int *missing) {
    void *f = library ? dlsym(library, name) : 0;
    if (!f) *missing = 1;
    return f;
}

static int load_wayland(void) {
    if (wl.ready) return 1;
    void *l = dlopen("libwayland-client.so.0", RTLD_NOW | RTLD_GLOBAL);
    int missing = 0;
#define WL(field, name) wl.field = symbol(l, "wl_" name, &missing)
    WL(fd, "display_get_fd");
    WL(create_queue, "display_create_queue");
    WL(queue_destroy, "event_queue_destroy");
    WL(create_wrapper, "proxy_create_wrapper");
    WL(wrapper_destroy, "proxy_wrapper_destroy");
    WL(set_queue, "proxy_set_queue");
    WL(marshal, "proxy_marshal_flags");
    WL(add_listener, "proxy_add_listener");
    WL(roundtrip, "display_roundtrip_queue");
    WL(dispatch_pending, "display_dispatch_queue_pending");
    WL(prepare_read, "display_prepare_read_queue");
    WL(read_events, "display_read_events");
    WL(cancel_read, "display_cancel_read");
    WL(flush, "display_flush");
    WL(destroy, "proxy_destroy");
    WL(version, "proxy_get_version");
    WL(registry, "registry_interface");
    WL(shm, "shm_interface");
    WL(shm_pool, "shm_pool_interface");
    WL(buffer, "buffer_interface");
    WL(callback, "callback_interface");
#undef WL
    wl.ready = !missing;
    return wl.ready;
}

static int load_xcb(void) {
    if (xcb.ready) return 1;
    void *l = dlopen("libxcb.so.1", RTLD_NOW | RTLD_GLOBAL);
    int missing = 0;
#define XCB(field, name) xcb.field = symbol(l, "xcb_" name, &missing)
    XCB(generate_id, "generate_id");
    XCB(create_gc, "create_gc");
    XCB(free_gc, "free_gc");
    XCB(put_image, "put_image");
    XCB(get_geometry, "get_geometry");
    XCB(geometry_reply, "get_geometry_reply");
    XCB(maximum_request, "get_maximum_request_length");
    XCB(flush, "flush");
#undef XCB
    xcb.ready = !missing;
    return xcb.ready;
}

// ---- Surfaces ----

struct surface {
    int kind;
    struct wl_display *display;
    struct wl_surface *wayland;
    xcb_connection_t *connection;
    uint32_t window;
};

static VkResult new_surface(struct surface s, VkSurfaceKHR *out) {
    struct surface *p = malloc(sizeof *p);
    if (!p) return VK_ERROR_OUT_OF_HOST_MEMORY;
    *p = s;
    *out = (VkSurfaceKHR)(uintptr_t)p;
    return VK_SUCCESS;
}

static struct surface *surface_of(VkSurfaceKHR s) { return (struct surface *)(uintptr_t)s; }

static VKAPI_ATTR VkResult VKAPI_CALL w_vkCreateWaylandSurfaceKHR(
    VkInstance i, const VkWaylandSurfaceCreateInfoKHR *info, const VkAllocationCallbacks *a,
    VkSurfaceKHR *out) {
    (void)i, (void)a;
    if (!load_wayland()) return VK_ERROR_INITIALIZATION_FAILED;
    return new_surface((struct surface){WAYLAND, info->display, info->surface, 0, 0}, out);
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkCreateXcbSurfaceKHR(
    VkInstance i, const VkXcbSurfaceCreateInfoKHR *info, const VkAllocationCallbacks *a,
    VkSurfaceKHR *out) {
    (void)i, (void)a;
    if (!load_xcb()) return VK_ERROR_INITIALIZATION_FAILED;
    return new_surface((struct surface){XCB, 0, 0, info->connection, info->window}, out);
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkCreateXlibSurfaceKHR(
    VkInstance i, const VkXlibSurfaceCreateInfoKHR *info, const VkAllocationCallbacks *a,
    VkSurfaceKHR *out) {
    (void)i, (void)a;
    void *l = dlopen("libX11-xcb.so.1", RTLD_NOW | RTLD_GLOBAL);
    xcb.of_display = l ? dlsym(l, "XGetXCBConnection") : 0;
    if (!load_xcb() || !xcb.of_display) return VK_ERROR_INITIALIZATION_FAILED;
    xcb_connection_t *c = xcb.of_display(info->dpy);
    return new_surface((struct surface){XLIB, 0, 0, c, (uint32_t)info->window}, out);
}

static VKAPI_ATTR void VKAPI_CALL w_vkDestroySurfaceKHR(VkInstance i, VkSurfaceKHR s,
                                                        const VkAllocationCallbacks *a) {
    (void)i, (void)a;
    free(surface_of(s));
}

static VKAPI_ATTR VkBool32 VKAPI_CALL w_vkGetPhysicalDeviceWaylandPresentationSupportKHR(
    VkPhysicalDevice p, uint32_t family, struct wl_display *d) {
    (void)p, (void)family, (void)d;
    return VK_TRUE;
}

static VKAPI_ATTR VkBool32 VKAPI_CALL w_vkGetPhysicalDeviceXcbPresentationSupportKHR(
    VkPhysicalDevice p, uint32_t family, xcb_connection_t *c, xcb_visualid_t v) {
    (void)p, (void)family, (void)c, (void)v;
    return VK_TRUE;
}

static VKAPI_ATTR VkBool32 VKAPI_CALL w_vkGetPhysicalDeviceXlibPresentationSupportKHR(
    VkPhysicalDevice p, uint32_t family, Display *d, VisualID v) {
    (void)p, (void)family, (void)d, (void)v;
    return VK_TRUE;
}

// The size of an X window; false once it is gone.
static int window_size(const struct surface *s, VkExtent2D *out, uint8_t *depth) {
    struct geometry *g =
        xcb.geometry_reply(s->connection, xcb.get_geometry(s->connection, s->window), 0);
    if (!g) return 0;
    *out = (VkExtent2D){g->width, g->height};
    if (depth) *depth = g->depth;
    free(g);
    return 1;
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkGetPhysicalDeviceSurfaceSupportKHR(
    VkPhysicalDevice p, uint32_t family, VkSurfaceKHR s, VkBool32 *supported) {
    (void)p, (void)family, (void)s;
    *supported = VK_TRUE;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkGetPhysicalDeviceSurfaceCapabilitiesKHR(
    VkPhysicalDevice p, VkSurfaceKHR surface, VkSurfaceCapabilitiesKHR *out) {
    (void)p;
    const struct surface *s = surface_of(surface);
    *out = (VkSurfaceCapabilitiesKHR){
        .minImageCount = 2,
        .maxImageCount = MAX_IMAGES,
        // Wayland: the window takes the size of what is shown in it.
        .currentExtent = {0xFFFFFFFF, 0xFFFFFFFF},
        .minImageExtent = {1, 1},
        .maxImageExtent = {16384, 16384},
        .maxImageArrayLayers = 1,
        .supportedTransforms = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR,
        .currentTransform = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR,
        .supportedCompositeAlpha =
            VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR | VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR,
        .supportedUsageFlags = VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT |
                               VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_STORAGE_BIT |
                               VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT |
                               VK_IMAGE_USAGE_INPUT_ATTACHMENT_BIT,
    };
    if (s->kind != WAYLAND) {
        if (!window_size(s, &out->currentExtent, 0)) return VK_ERROR_SURFACE_LOST_KHR;
        out->minImageExtent = out->maxImageExtent = out->currentExtent;
    }
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkGetPhysicalDeviceSurfaceCapabilities2KHR(
    VkPhysicalDevice p, const VkPhysicalDeviceSurfaceInfo2KHR *info,
    VkSurfaceCapabilities2KHR *out) {
    return w_vkGetPhysicalDeviceSurfaceCapabilitiesKHR(p, info->surface, &out->surfaceCapabilities);
}

static const VkSurfaceFormatKHR formats[] = {
    {VK_FORMAT_B8G8R8A8_UNORM, VK_COLOR_SPACE_SRGB_NONLINEAR_KHR},
    {VK_FORMAT_B8G8R8A8_SRGB, VK_COLOR_SPACE_SRGB_NONLINEAR_KHR},
};

static VKAPI_ATTR VkResult VKAPI_CALL w_vkGetPhysicalDeviceSurfaceFormatsKHR(
    VkPhysicalDevice p, VkSurfaceKHR s, uint32_t *count, VkSurfaceFormatKHR *out) {
    (void)p, (void)s;
    return answer_list(formats, COUNT(formats), sizeof *formats, count, out);
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkGetPhysicalDeviceSurfaceFormats2KHR(
    VkPhysicalDevice p, const VkPhysicalDeviceSurfaceInfo2KHR *info, uint32_t *count,
    VkSurfaceFormat2KHR *out) {
    (void)p, (void)info;
    if (!out) {
        *count = COUNT(formats);
        return VK_SUCCESS;
    }
    uint32_t take = *count < COUNT(formats) ? *count : COUNT(formats);
    for (uint32_t i = 0; i < take; i++) out[i].surfaceFormat = formats[i];
    *count = take;
    return take < COUNT(formats) ? VK_INCOMPLETE : VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkGetPhysicalDeviceSurfacePresentModesKHR(
    VkPhysicalDevice p, VkSurfaceKHR s, uint32_t *count, VkPresentModeKHR *out) {
    (void)p, (void)s;
    static const VkPresentModeKHR modes[] = {
        VK_PRESENT_MODE_FIFO_KHR, VK_PRESENT_MODE_MAILBOX_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR};
    return answer_list(modes, COUNT(modes), sizeof *modes, count, out);
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkGetPhysicalDevicePresentRectanglesKHR(
    VkPhysicalDevice p, VkSurfaceKHR surface, uint32_t *count, VkRect2D *out) {
    VkSurfaceCapabilitiesKHR c;
    w_vkGetPhysicalDeviceSurfaceCapabilitiesKHR(p, surface, &c);
    VkRect2D all = {{0, 0}, c.currentExtent};
    return answer_list(&all, 1, sizeof all, count, out);
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkGetDeviceGroupPresentCapabilitiesKHR(
    VkDevice d, VkDeviceGroupPresentCapabilitiesKHR *out) {
    (void)d;
    memset(out->presentMask, 0, sizeof out->presentMask);
    out->presentMask[0] = 1;
    out->modes = VK_DEVICE_GROUP_PRESENT_MODE_LOCAL_BIT_KHR;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkGetDeviceGroupSurfacePresentModesKHR(
    VkDevice d, VkSurfaceKHR s, VkDeviceGroupPresentModeFlagsKHR *out) {
    (void)d, (void)s;
    *out = VK_DEVICE_GROUP_PRESENT_MODE_LOCAL_BIT_KHR;
    return VK_SUCCESS;
}

// ---- Swapchains ----

struct image {
    VkImage image;
    VkDeviceMemory memory;
    VkBuffer staging;
    VkDeviceMemory staging_memory;
    uint8_t *pixels;
    // The copy to `staging`, recorded once for each queue family that presents it.
    VkCommandBuffer copy[MAX_FAMILIES];
    // Wayland: the shared memory the compositor reads.
    struct wl_proxy *buffer;
    uint8_t *shared;
};

struct swapchain {
    struct device *device;
    struct surface *surface;
    VkExtent2D extent;
    VkPresentModeKHR mode;
    uint32_t count, next;
    struct image images[MAX_IMAGES];
    VkCommandPool pools[MAX_FAMILIES];
    VkFence fence;
    struct timespec shown;
    // Wayland.
    struct wl_event_queue *queue;
    struct wl_proxy *registry, *shm, *target, *frame;
    // X.
    uint32_t gc;
    uint8_t depth;
};

static struct swapchain *swapchain_of(VkSwapchainKHR s) { return (struct swapchain *)(uintptr_t)s; }

static void global(void *data, struct wl_proxy *registry, uint32_t name, const char *interface,
                   uint32_t version) {
    struct swapchain *s = data;
    (void)version;
    if (!strcmp(interface, "wl_shm") && !s->shm)
        s->shm = wl.marshal(registry, 0, wl.shm, 1, 0, name, "wl_shm", 1, (void *)0);
}

static void global_remove(void *data, struct wl_proxy *registry, uint32_t name) {
    (void)data, (void)registry, (void)name;
}

static void (*registry_listener[])(void) = {(void (*)(void))global, (void (*)(void))global_remove};

static void done(void *data, struct wl_proxy *callback, uint32_t time) {
    struct swapchain *s = data;
    (void)time;
    wl.destroy(callback);
    s->frame = 0;
}

static void (*frame_listener[])(void) = {(void (*)(void))done};

static uint32_t memory_type(struct device *d, uint32_t bits, VkMemoryPropertyFlags wanted,
                            VkMemoryPropertyFlags preferred) {
    VkPhysicalDeviceMemoryProperties m;
    static int index = -1;
    if (index < 0) index = command_index("vkGetPhysicalDeviceMemoryProperties");
    uint64_t a[16] = {real(d->physical), (uint64_t)&m};
    host_call(FN(d->physical, index), a);
    for (int pass = 0; pass < 2; pass++) {
        VkMemoryPropertyFlags flags = pass ? wanted : wanted | preferred;
        for (uint32_t i = 0; i < m.memoryTypeCount; i++)
            if (bits & (1u << i) && (m.memoryTypes[i].propertyFlags & flags) == flags) return i;
    }
    return 0;
}

static VkResult new_image(struct swapchain *s, struct image *i,
                          const VkSwapchainCreateInfoKHR *info) {
    VkDevice device = (VkDevice)s->device;
    VkImageFormatListCreateInfo list = {VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO};
    VkImageCreateInfo create = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .imageType = VK_IMAGE_TYPE_2D,
        .format = info->imageFormat,
        .extent = {s->extent.width, s->extent.height, 1},
        .mipLevels = 1,
        .arrayLayers = info->imageArrayLayers,
        .samples = VK_SAMPLE_COUNT_1_BIT,
        .tiling = VK_IMAGE_TILING_OPTIMAL,
        .usage = info->imageUsage | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
        .sharingMode = info->imageSharingMode,
        .queueFamilyIndexCount = info->queueFamilyIndexCount,
        .pQueueFamilyIndices = info->pQueueFamilyIndices,
    };
    if (info->flags & VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR) {
        create.flags = VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT | VK_IMAGE_CREATE_EXTENDED_USAGE_BIT;
        for (const VkBaseInStructure *p = info->pNext; p; p = p->pNext)
            if (p->sType == VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO) {
                const VkImageFormatListCreateInfo *from = (const void *)p;
                list.viewFormatCount = from->viewFormatCount;
                list.pViewFormats = from->pViewFormats;
                create.pNext = &list;
            }
    }
    VkResult r = t_vkCreateImage(device, &create, 0, &i->image);
    if (r) return r;
    VkMemoryRequirements need;
    t_vkGetImageMemoryRequirements(device, i->image, &need);
    VkMemoryAllocateInfo allocate = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, 0, need.size};
    allocate.memoryTypeIndex =
        memory_type(s->device, need.memoryTypeBits, 0, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    r = t_vkAllocateMemory(device, &allocate, 0, &i->memory);
    if (!r) r = t_vkBindImageMemory(device, i->image, i->memory, 0);
    if (r) return r;

    VkBufferCreateInfo buffer = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                                 .size = (VkDeviceSize)s->extent.width * s->extent.height * 4,
                                 .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT};
    r = t_vkCreateBuffer(device, &buffer, 0, &i->staging);
    if (r) return r;
    t_vkGetBufferMemoryRequirements(device, i->staging, &need);
    allocate.allocationSize = need.size;
    // Cached memory: the processor reads it back.
    allocate.memoryTypeIndex = memory_type(
        s->device, need.memoryTypeBits,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
        VK_MEMORY_PROPERTY_HOST_CACHED_BIT);
    r = t_vkAllocateMemory(device, &allocate, 0, &i->staging_memory);
    if (!r) r = t_vkBindBufferMemory(device, i->staging, i->staging_memory, 0);
    if (!r) r = t_vkMapMemory(device, i->staging_memory, 0, VK_WHOLE_SIZE, 0, (void **)&i->pixels);
    if (r || s->surface->kind != WAYLAND) return r;

    size_t size = buffer.size;
    int fd = memfd_create("elfo-swapchain", MFD_CLOEXEC);
    if (fd < 0 || ftruncate(fd, size)) return VK_ERROR_OUT_OF_HOST_MEMORY;
    i->shared = mmap(0, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (i->shared == MAP_FAILED) {
        i->shared = 0;
        close(fd);
        return VK_ERROR_OUT_OF_HOST_MEMORY;
    }
    struct wl_proxy *pool =
        wl.marshal(s->shm, 0, wl.shm_pool, 1, 0, (void *)0, fd, (int32_t)size);
    // Format 1: XRGB8888, which is B8G8R8A8 with the alpha ignored.
    i->buffer = wl.marshal(pool, 0, wl.buffer, 1, 0, (void *)0, 0, (int32_t)s->extent.width,
                           (int32_t)s->extent.height, (int32_t)s->extent.width * 4, 1u);
    wl.marshal(pool, 1, 0, 1, 1 /* destroy */);
    wl.flush(s->surface->display);
    close(fd);
    return VK_SUCCESS;
}

static void free_swapchain(struct swapchain *s) {
    VkDevice device = (VkDevice)s->device;
    for (uint32_t k = 0; k < s->count; k++) {
        struct image *i = &s->images[k];
        t_vkDestroyImage(device, i->image, 0);
        t_vkFreeMemory(device, i->memory, 0);
        t_vkDestroyBuffer(device, i->staging, 0);
        t_vkFreeMemory(device, i->staging_memory, 0);
        if (i->buffer) wl.marshal(i->buffer, 0, 0, 1, 1 /* destroy */);
        if (i->shared) munmap(i->shared, (size_t)s->extent.width * s->extent.height * 4);
    }
    for (int f = 0; f < MAX_FAMILIES; f++)
        if (s->pools[f]) h_vkDestroyCommandPool(device, s->pools[f], 0);
    if (s->fence) t_vkDestroyFence(device, s->fence, 0);
    if (s->queue) {
        if (s->frame) wl.destroy(s->frame);
        if (s->target) wl.wrapper_destroy(s->target);
        if (s->shm) wl.destroy(s->shm);
        if (s->registry) wl.destroy(s->registry);
        wl.queue_destroy(s->queue);
    }
    if (s->gc) xcb.free_gc(s->surface->connection, s->gc);
    free(s);
}

// The objects this driver makes on the program's connection, on a queue of their own.
static int connect_wayland(struct swapchain *s) {
    struct wl_display *display = s->surface->display;
    s->queue = wl.create_queue(display);
    struct wl_proxy *wrapper = wl.create_wrapper(display);
    wl.set_queue(wrapper, s->queue);
    // wl_display.get_registry
    s->registry = wl.marshal(wrapper, 1, wl.registry, 1, 0, (void *)0);
    wl.wrapper_destroy(wrapper);
    wl.add_listener(s->registry, registry_listener, s);
    wl.roundtrip(display, s->queue);
    if (!s->shm) return 0;
    s->target = wl.create_wrapper(s->surface->wayland);
    wl.set_queue(s->target, s->queue);
    return 1;
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkCreateSwapchainKHR(VkDevice device,
                                                             const VkSwapchainCreateInfoKHR *info,
                                                             const VkAllocationCallbacks *a,
                                                             VkSwapchainKHR *out) {
    (void)a;
    struct swapchain *s = calloc(1, sizeof *s);
    if (!s) return VK_ERROR_OUT_OF_HOST_MEMORY;
    s->device = (struct device *)device;
    s->surface = surface_of(info->surface);
    s->extent = info->imageExtent;
    s->mode = info->presentMode;
    s->count = info->minImageCount < 3 ? 3 : info->minImageCount;
    if (s->count > MAX_IMAGES) s->count = MAX_IMAGES;
    VkFenceCreateInfo fence = {VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkResult r = t_vkCreateFence(device, &fence, 0, &s->fence);
    if (!r && s->surface->kind == WAYLAND) {
        if (!connect_wayland(s)) r = VK_ERROR_SURFACE_LOST_KHR;
    } else if (!r) {
        VkExtent2D now;
        if (window_size(s->surface, &now, &s->depth)) {
            s->gc = xcb.generate_id(s->surface->connection);
            xcb.create_gc(s->surface->connection, s->gc, s->surface->window, 0, 0);
        } else {
            r = VK_ERROR_SURFACE_LOST_KHR;
        }
    }
    for (uint32_t k = 0; !r && k < s->count; k++) r = new_image(s, &s->images[k], info);
    if (r) {
        free_swapchain(s);
        return r;
    }
    *out = (VkSwapchainKHR)(uintptr_t)s;
    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL w_vkDestroySwapchainKHR(VkDevice device, VkSwapchainKHR s,
                                                          const VkAllocationCallbacks *a) {
    (void)device, (void)a;
    if (s) free_swapchain(swapchain_of(s));
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkGetSwapchainImagesKHR(VkDevice device, VkSwapchainKHR s,
                                                                uint32_t *count, VkImage *out) {
    (void)device;
    struct swapchain *chain = swapchain_of(s);
    VkImage images[MAX_IMAGES];
    for (uint32_t k = 0; k < chain->count; k++) images[k] = chain->images[k].image;
    return answer_list(images, chain->count, sizeof *images, count, out);
}

// Presenting is done when it returns, so the image after the last one is free: only the
// semaphore and the fence of the program have to be signaled.
static VkResult acquire(VkDevice device, VkSwapchainKHR handle, VkSemaphore semaphore,
                        VkFence fence, uint32_t *index) {
    struct swapchain *s = swapchain_of(handle);
    *index = s->next;
    s->next = (s->next + 1) % s->count;
    if (!semaphore && !fence) return VK_SUCCESS;
    VkQueue queue;
    h_vkGetDeviceQueue(device, s->device->first_family, 0, &queue);
    VkSubmitInfo signal = {VK_STRUCTURE_TYPE_SUBMIT_INFO};
    signal.signalSemaphoreCount = semaphore != 0;
    signal.pSignalSemaphores = &semaphore;
    return h_vkQueueSubmit(queue, 1, &signal, fence);
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkAcquireNextImageKHR(VkDevice device, VkSwapchainKHR s,
                                                              uint64_t timeout,
                                                              VkSemaphore semaphore, VkFence fence,
                                                              uint32_t *index) {
    (void)timeout;
    return acquire(device, s, semaphore, fence, index);
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkAcquireNextImage2KHR(
    VkDevice device, const VkAcquireNextImageInfoKHR *info, uint32_t *index) {
    return acquire(device, info->swapchain, info->semaphore, info->fence, index);
}

static VkResult record(struct swapchain *s, struct image *i, uint32_t family) {
    VkDevice device = (VkDevice)s->device;
    VkResult r = VK_SUCCESS;
    if (!s->pools[family]) {
        VkCommandPoolCreateInfo pool = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, 0, 0, family};
        r = t_vkCreateCommandPool(device, &pool, 0, &s->pools[family]);
        if (r) return r;
    }
    VkCommandBufferAllocateInfo allocate = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, 0,
                                            s->pools[family], VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1};
    VkCommandBuffer c;
    r = h_vkAllocateCommandBuffers(device, &allocate, &c);
    if (r) return r;
    VkCommandBufferBeginInfo begin = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    r = t_vkBeginCommandBuffer(c, &begin);
    VkImageMemoryBarrier image = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        .srcAccessMask = VK_ACCESS_MEMORY_WRITE_BIT,
        .dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT,
        .oldLayout = VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
        .newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .image = i->image,
        .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1},
    };
    t_vkCmdPipelineBarrier(c, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0,
                           0, 0, 0, 0, 1, &image);
    VkBufferImageCopy region = {.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                                .imageExtent = {s->extent.width, s->extent.height, 1}};
    t_vkCmdCopyImageToBuffer(c, i->image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, i->staging, 1,
                             &region);
    image.srcAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
    image.dstAccessMask = VK_ACCESS_MEMORY_READ_BIT;
    image.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
    image.newLayout = VK_IMAGE_LAYOUT_PRESENT_SRC_KHR;
    VkMemoryBarrier host = {VK_STRUCTURE_TYPE_MEMORY_BARRIER, 0, VK_ACCESS_TRANSFER_WRITE_BIT,
                            VK_ACCESS_HOST_READ_BIT};
    t_vkCmdPipelineBarrier(c, VK_PIPELINE_STAGE_TRANSFER_BIT,
                           VK_PIPELINE_STAGE_ALL_COMMANDS_BIT | VK_PIPELINE_STAGE_HOST_BIT, 0, 1,
                           &host, 0, 0, 1, &image);
    if (!r) r = t_vkEndCommandBuffer(c);
    i->copy[family] = c;
    return r;
}

// Waits for the compositor to ask for the next frame, a tenth of a second at most (a window
// that is not seen gets no frames).
static void wait_frame(struct swapchain *s) {
    struct wl_display *display = s->surface->display;
    for (int tries = 0; s->frame && tries < 10; tries++) {
        while (wl.prepare_read(display, s->queue)) wl.dispatch_pending(display, s->queue);
        if (!s->frame) {
            wl.cancel_read(display);
            break;
        }
        wl.flush(display);
        struct pollfd p = {wl.fd(display), POLLIN, 0};
        if (poll(&p, 1, 10) > 0)
            wl.read_events(display);
        else
            wl.cancel_read(display);
        wl.dispatch_pending(display, s->queue);
    }
}

// Sixty frames a second at most, where nothing else paces a FIFO swapchain.
static void pace(struct swapchain *s) {
    struct timespec until = s->shown;
    until.tv_nsec += 1000000000 / 60;
    if (until.tv_nsec >= 1000000000) until.tv_sec++, until.tv_nsec -= 1000000000;
    clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &until, 0);
    clock_gettime(CLOCK_MONOTONIC, &s->shown);
}

static VkResult show(struct swapchain *s, struct image *i) {
    uint32_t w = s->extent.width, h = s->extent.height;
    if (s->surface->kind == WAYLAND) {
        int vsync = s->mode == VK_PRESENT_MODE_FIFO_KHR;
        if (vsync) wait_frame(s);
        wl.dispatch_pending(s->surface->display, s->queue);
        memcpy(i->shared, i->pixels, (size_t)w * h * 4);
        uint32_t version = wl.version(s->target);
        if (vsync && !s->frame) {
            // wl_surface.frame
            s->frame = wl.marshal(s->target, 3, wl.callback, version, 0, (void *)0);
            wl.add_listener(s->frame, frame_listener, s);
        }
        // wl_surface.attach, damage and commit
        wl.marshal(s->target, 1, 0, version, 0, i->buffer, 0, 0);
        wl.marshal(s->target, 2, 0, version, 0, 0, 0, (int32_t)w, (int32_t)h);
        wl.marshal(s->target, 6, 0, version, 0);
        wl.flush(s->surface->display);
        return VK_SUCCESS;
    }
    xcb_connection_t *c = s->surface->connection;
    if (s->mode == VK_PRESENT_MODE_FIFO_KHR) pace(s);
    // In rows, as a request has a largest size.
    uint32_t room = xcb.maximum_request(c) * 4 - 64;
    uint32_t rows = room / (w * 4);
    if (!rows) return VK_ERROR_SURFACE_LOST_KHR;
    for (uint32_t y = 0; y < h; y += rows) {
        uint32_t n = h - y < rows ? h - y : rows;
        xcb.put_image(c, 2 /* Z_PIXMAP */, s->surface->window, s->gc, w, n, 0, y, 0, s->depth,
                      w * 4 * n, i->pixels + (size_t)y * w * 4);
    }
    xcb.flush(c);
    VkExtent2D now;
    if (!window_size(s->surface, &now, 0)) return VK_ERROR_SURFACE_LOST_KHR;
    return now.width == w && now.height == h ? VK_SUCCESS : VK_SUBOPTIMAL_KHR;
}

static VKAPI_ATTR VkResult VKAPI_CALL w_vkQueuePresentKHR(VkQueue queue,
                                                          const VkPresentInfoKHR *info) {
    // The queue is one of the device's: its family picks the command buffers.
    struct device *d = swapchain_of(info->pSwapchains[0])->device;
    uint32_t family = d->queue_family[(struct handle *)queue - d->queues];
    if (family >= MAX_FAMILIES) return VK_ERROR_DEVICE_LOST;
    VkPipelineStageFlags *stages = malloc(info->waitSemaphoreCount * sizeof *stages + 1);
    for (uint32_t k = 0; k < info->waitSemaphoreCount; k++)
        stages[k] = VK_PIPELINE_STAGE_ALL_COMMANDS_BIT;
    VkResult worst = VK_SUCCESS;
    for (uint32_t k = 0; k < info->swapchainCount; k++) {
        struct swapchain *s = swapchain_of(info->pSwapchains[k]);
        struct image *i = &s->images[info->pImageIndices[k]];
        VkResult r = i->copy[family] ? VK_SUCCESS : record(s, i, family);
        if (!r) {
            VkSubmitInfo submit = {VK_STRUCTURE_TYPE_SUBMIT_INFO};
            if (!k) {
                submit.waitSemaphoreCount = info->waitSemaphoreCount;
                submit.pWaitSemaphores = info->pWaitSemaphores;
                submit.pWaitDstStageMask = stages;
            }
            submit.commandBufferCount = 1;
            submit.pCommandBuffers = &i->copy[family];
            r = h_vkQueueSubmit(queue, 1, &submit, s->fence);
        }
        if (!r) r = t_vkWaitForFences((VkDevice)d, 1, &s->fence, VK_TRUE, UINT64_MAX);
        if (!r) r = t_vkResetFences((VkDevice)d, 1, &s->fence);
        if (!r) r = show(s, i);
        if (info->pResults) info->pResults[k] = r;
        if (r < 0 || (r && !worst)) worst = r;
    }
    free(stages);
    return worst;
}

struct window_command {
    const char *name;
    int level;
    PFN_vkVoidFunction function;
};

#define WSI(level, name) {#name, level, (PFN_vkVoidFunction)w_##name}

static const struct window_command window_commands[] = {
    WSI(1, vkCreateWaylandSurfaceKHR),
    WSI(1, vkCreateXcbSurfaceKHR),
    WSI(1, vkCreateXlibSurfaceKHR),
    WSI(1, vkDestroySurfaceKHR),
    WSI(1, vkGetPhysicalDeviceWaylandPresentationSupportKHR),
    WSI(1, vkGetPhysicalDeviceXcbPresentationSupportKHR),
    WSI(1, vkGetPhysicalDeviceXlibPresentationSupportKHR),
    WSI(1, vkGetPhysicalDeviceSurfaceSupportKHR),
    WSI(1, vkGetPhysicalDeviceSurfaceCapabilitiesKHR),
    WSI(1, vkGetPhysicalDeviceSurfaceCapabilities2KHR),
    WSI(1, vkGetPhysicalDeviceSurfaceFormatsKHR),
    WSI(1, vkGetPhysicalDeviceSurfaceFormats2KHR),
    WSI(1, vkGetPhysicalDeviceSurfacePresentModesKHR),
    WSI(1, vkGetPhysicalDevicePresentRectanglesKHR),
    WSI(2, vkGetDeviceGroupPresentCapabilitiesKHR),
    WSI(2, vkGetDeviceGroupSurfacePresentModesKHR),
    WSI(2, vkCreateSwapchainKHR),
    WSI(2, vkDestroySwapchainKHR),
    WSI(2, vkGetSwapchainImagesKHR),
    WSI(2, vkAcquireNextImageKHR),
    WSI(2, vkAcquireNextImage2KHR),
    WSI(2, vkQueuePresentKHR),
};
