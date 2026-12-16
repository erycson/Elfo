// Runs a LADSPA plugin for module-ladspa-sink: the plugin is Linux code, so it runs as a
// program of the container, with the container's C library. Elfo's sound server writes blocks of
// interleaved floats to its input and reads them back from its output.
//
// Usage: ladspa-host PLUGIN LABEL RATE CHANNELS [CONTROLS [INPUT_PORTS OUTPUT_PORTS]]
#include <dlfcn.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

// The parts of the LADSPA 1.1 interface (ladspa.h) used here.
typedef float LADSPA_Data;
typedef void *LADSPA_Handle;
typedef struct {
    int HintDescriptor;
    LADSPA_Data LowerBound, UpperBound;
} LADSPA_PortRangeHint;
typedef struct LADSPA_Descriptor {
    unsigned long UniqueID;
    const char *Label;
    int Properties;
    const char *Name, *Maker, *Copyright;
    unsigned long PortCount;
    const int *PortDescriptors;
    const char *const *PortNames;
    const LADSPA_PortRangeHint *PortRangeHints;
    void *ImplementationData;
    LADSPA_Handle (*instantiate)(const struct LADSPA_Descriptor *, unsigned long);
    void (*connect_port)(LADSPA_Handle, unsigned long, LADSPA_Data *);
    void (*activate)(LADSPA_Handle);
    void (*run)(LADSPA_Handle, unsigned long);
    void (*run_adding)(LADSPA_Handle, unsigned long);
    void (*set_run_adding_gain)(LADSPA_Handle, LADSPA_Data);
    void (*deactivate)(LADSPA_Handle);
    void (*cleanup)(LADSPA_Handle);
} LADSPA_Descriptor;

#define PORT_INPUT 1
#define PORT_OUTPUT 2
#define PORT_CONTROL 4
#define PORT_AUDIO 8

#define FRAMES 1024
#define CHANNELS 32

static int transfer(int fd, void *data, size_t n, int writing) {
    char *at = data;
    while (n) {
        ssize_t got = writing ? write(fd, at, n) : read(fd, at, n);
        if (got <= 0) return 0;
        at += got;
        n -= got;
    }
    return 1;
}

static void *load(const char *plugin) {
    char path[4096];
    const char *dot = strstr(plugin, ".so") ? "" : ".so";
    if (strchr(plugin, '/')) return dlopen(plugin, RTLD_NOW);
    const char *list = getenv("LADSPA_PATH");
    if (!list) list = "/usr/lib/ladspa:/usr/local/lib/ladspa:/usr/lib64/ladspa:"
                      "/usr/lib/x86_64-linux-gnu/ladspa";
    while (*list) {
        size_t n = strcspn(list, ":");
        snprintf(path, sizeof path, "%.*s/%s%s", (int)n, list, plugin, dot);
        void *lib = dlopen(path, RTLD_NOW);
        if (lib) return lib;
        list += n + (list[n] == ':');
    }
    return NULL;
}

// Puts the ports named in `names` in place of the first ones found.
static unsigned long named(const LADSPA_Descriptor *d, const char *names, int kind,
                           unsigned long *ports) {
    unsigned long n = 0;
    while (*names && n < CHANNELS) {
        size_t length = strcspn(names, ",");
        unsigned long p = 0;
        while (p < d->PortCount && !((d->PortDescriptors[p] & kind) == kind &&
                                     strlen(d->PortNames[p]) == length &&
                                     !memcmp(d->PortNames[p], names, length)))
            p++;
        if (p == d->PortCount) return 0;
        ports[n++] = p;
        names += length + (names[length] == ',');
    }
    return n;
}

// The value the plugin suggests for a control left out.
static LADSPA_Data suggested(const LADSPA_PortRangeHint *h, unsigned long rate) {
    int d = h->HintDescriptor;
    float low = h->LowerBound, high = h->UpperBound;
    if (d & 0x8) low *= rate, high *= rate;
    int log_scale = (d & 0x10) && low > 0 && high > 0;
    float share = -1;
    switch (d & 0x3C0) {
    case 0x40: return low;
    case 0x80: share = 0.25f; break;
    case 0xC0: share = 0.5f; break;
    case 0x100: share = 0.75f; break;
    case 0x140: return high;
    case 0x200: return 0;
    case 0x240: return 1;
    case 0x280: return 100;
    case 0x2C0: return 440;
    default: return (d & 0x1) ? low : 0;
    }
    float v = log_scale ? expf(logf(low) * (1 - share) + logf(high) * share)
                        : low * (1 - share) + high * share;
    return (d & 0x20) ? roundf(v) : v;
}

int main(int argc, char **argv) {
    if (argc < 5) return 2;
    unsigned long rate = strtoul(argv[3], NULL, 10);
    unsigned long channels = strtoul(argv[4], NULL, 10);
    void *lib = load(argv[1]);
    if (!lib || channels < 1 || channels > CHANNELS) return 1;
    const LADSPA_Descriptor *(*get)(unsigned long);
    *(void **)&get = dlsym(lib, "ladspa_descriptor");
    if (!get) return 1;
    const LADSPA_Descriptor *d = NULL;
    for (unsigned long i = 0; (d = get(i)) && strcmp(d->Label, argv[2]); i++) {
    }
    if (!d) return 1;

    static unsigned long in_ports[CHANNELS], out_ports[CHANNELS];
    unsigned long inputs = 0, outputs = 0, controls = 0;
    for (unsigned long p = 0; p < d->PortCount; p++) {
        int kind = d->PortDescriptors[p];
        if (kind & PORT_AUDIO) {
            if ((kind & PORT_INPUT) && inputs < CHANNELS) in_ports[inputs++] = p;
            if ((kind & PORT_OUTPUT) && outputs < CHANNELS) out_ports[outputs++] = p;
        } else if (kind & PORT_INPUT) {
            controls++;
        }
    }
    if (argc > 6 && *argv[6]) inputs = named(d, argv[6], PORT_AUDIO | PORT_INPUT, in_ports);
    if (argc > 7 && *argv[7]) outputs = named(d, argv[7], PORT_AUDIO | PORT_OUTPUT, out_ports);
    // One instance for each set of channels the plugin takes.
    if (!inputs || !outputs || channels % inputs || inputs != outputs) return 1;
    unsigned long instances = channels / inputs;

    LADSPA_Data *values = calloc(d->PortCount, sizeof *values);
    const char *given = argc > 5 && *argv[5] ? argv[5] : NULL;
    unsigned long listed = 0;
    for (unsigned long p = 0; p < d->PortCount; p++) {
        if (d->PortDescriptors[p] != (PORT_CONTROL | PORT_INPUT)) continue;
        values[p] = suggested(&d->PortRangeHints[p], rate);
        if (!given) continue;
        size_t n = strcspn(given, ",");
        if (n) values[p] = strtof(given, NULL);
        listed++;
        given = given[n] ? given + n + 1 : NULL;
    }
    // As PulseAudio: every control or none, and no more than there are.
    if (argc > 5 && *argv[5] && (given || listed != controls)) return 1;

    static float frames[FRAMES * CHANNELS], in[CHANNELS][FRAMES], out[CHANNELS][FRAMES];
    static LADSPA_Handle handles[CHANNELS];
    for (unsigned long k = 0; k < instances; k++) {
        handles[k] = d->instantiate(d, rate);
        if (!handles[k]) return 1;
        for (unsigned long p = 0; p < d->PortCount; p++)
            if (d->PortDescriptors[p] & PORT_CONTROL) d->connect_port(handles[k], p, &values[p]);
        for (unsigned long i = 0; i < inputs; i++) {
            d->connect_port(handles[k], in_ports[i], in[k * inputs + i]);
            d->connect_port(handles[k], out_ports[i], out[k * inputs + i]);
        }
        if (d->activate) d->activate(handles[k]);
    }
    char ready = 'y';
    if (!transfer(1, &ready, 1, 1)) return 1;
    uint32_t n;
    while (transfer(0, &n, sizeof n, 0) && n <= FRAMES) {
        if (!transfer(0, frames, n * channels * sizeof *frames, 0)) break;
        for (uint32_t f = 0; f < n; f++)
            for (unsigned long c = 0; c < channels; c++) in[c][f] = frames[f * channels + c];
        for (unsigned long k = 0; k < instances; k++) d->run(handles[k], n);
        for (uint32_t f = 0; f < n; f++)
            for (unsigned long c = 0; c < channels; c++) frames[f * channels + c] = out[c][f];
        if (!transfer(1, frames, n * channels * sizeof *frames, 1)) break;
    }
    return 0;
}
