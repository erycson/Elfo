// A LADSPA plugin for the tests: one channel, scaled by its control.
#include <stdlib.h>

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

static LADSPA_Handle instantiate(const LADSPA_Descriptor *d, unsigned long rate) {
    return calloc(3, sizeof(LADSPA_Data *));
}

static void connect_port(LADSPA_Handle h, unsigned long port, LADSPA_Data *data) {
    ((LADSPA_Data **)h)[port] = data;
}

static void run(LADSPA_Handle h, unsigned long frames) {
    LADSPA_Data **port = h;
    for (unsigned long i = 0; i < frames; i++) port[2][i] = port[1][i] * *port[0];
}

// A control input, an audio input and an audio output.
static const int kinds[] = {4 | 1, 8 | 1, 8 | 2};
static const char *const names[] = {"Gain", "Input", "Output"};
static const LADSPA_PortRangeHint hints[3];

static const LADSPA_Descriptor amp = {
    .UniqueID = 1,
    .Label = "amp",
    .Name = "Elfo test amplifier",
    .Maker = "Elfo",
    .Copyright = "None",
    .PortCount = 3,
    .PortDescriptors = kinds,
    .PortNames = names,
    .PortRangeHints = hints,
    .instantiate = instantiate,
    .connect_port = connect_port,
    .run = run,
};

const LADSPA_Descriptor *ladspa_descriptor(unsigned long index) {
    return index ? NULL : &amp;
}
