"""Writes thunks.c, the part of the guest's Vulkan driver that only passes calls on, from vk.xml.

Usage: python gen.py <Vulkan-Headers>/registry/vk.xml
"""

import pathlib
import sys
import xml.etree.ElementTree as ET

# Commands icd.c writes by hand: they wrap or unwrap handles, or are about the window system.
BY_HAND = {
    "vkGetInstanceProcAddr", "vkGetDeviceProcAddr", "vkCreateInstance", "vkDestroyInstance",
    "vkEnumeratePhysicalDevices", "vkEnumeratePhysicalDeviceGroups", "vkCreateDevice",
    "vkDestroyDevice", "vkGetDeviceQueue", "vkGetDeviceQueue2", "vkAllocateCommandBuffers",
    "vkFreeCommandBuffers", "vkDestroyCommandPool", "vkQueueSubmit", "vkQueueSubmit2",
    "vkQueueWaitIdle", "vkQueueBindSparse", "vkCmdExecuteCommands",
    "vkEnumerateInstanceExtensionProperties", "vkEnumerateDeviceExtensionProperties",
    "vkEnumerateInstanceLayerProperties", "vkEnumerateDeviceLayerProperties",
}
# Window system extensions icd.c implements itself.
OURS = {
    "VK_KHR_surface", "VK_KHR_swapchain", "VK_KHR_wayland_surface", "VK_KHR_xcb_surface",
    "VK_KHR_xlib_surface", "VK_KHR_get_surface_capabilities2",
}
# Extensions a guest is not offered: they call back into the program, or are about displays and
# presentation the driver does not have.
HIDDEN = (
    "debug_report", "debug_utils", "device_memory_report", "display", "full_screen",
    "swapchain_maintenance", "present_id", "present_wait", "present_mode", "present_barrier",
    "incremental_present", "shared_presentable", "hdr_metadata", "headless_surface",
    "surface_maintenance", "surface_protected", "frame_boundary", "layer_settings",
    "present_timing", "low_latency", "anti_lag", "external_memory_win32", "external_compute_queue",
)


def api(element):
    return "vulkan" in element.get("api", "vulkan").split(",")


def main(xml):
    registry = ET.parse(xml).getroot()
    dispatchable, structs = set(), set()
    for t in registry.find("types"):
        category = t.get("category")
        name = t.get("name") or t.findtext("name")
        if category == "handle" and t.findtext("type") == "VK_DEFINE_HANDLE":
            dispatchable.add(name)
        if category in ("struct", "union"):
            structs.add(name)

    commands, aliases = {}, {}
    for c in registry.find("commands"):
        if not api(c):
            continue
        if c.get("alias"):
            aliases[c.get("name")] = c.get("alias")
            continue
        proto = c.find("proto")
        params = []
        for p in c.findall("param"):
            if not api(p):
                continue
            decl = " ".join("".join(p.itertext()).split())
            params.append((p.findtext("type"), p.findtext("name"), decl))
        commands[proto.findtext("name")] = (proto.findtext("type"), params)

    wanted, extensions = [], {"instance": [], "device": []}

    def require(block):
        for r in block.findall("require"):
            if api(r):
                wanted.extend(c.get("name") for c in r.findall("command"))

    for f in registry.findall("feature"):
        if api(f):
            require(f)
    for e in registry.find("extensions"):
        name = e.get("name")
        if "vulkan" not in e.get("supported", "").split(",") or e.get("platform") or e.get("provisional"):
            continue
        if name in OURS or any(word in name for word in HIDDEN):
            continue
        extensions[e.get("type")].append(name)
        require(e)

    out = ["// Written by gen.py from vk.xml; do not edit.", ""]
    table = []
    wanted = list(dict.fromkeys(wanted + sorted(BY_HAND)))
    for index, name in enumerate(wanted):
        target = name
        while target in aliases:
            target = aliases[target]
        result, params = commands[target]
        first = params[0][0] if params else None
        if name == "vkGetInstanceProcAddr" or first not in dispatchable:
            level = 0
        elif first in ("VkInstance", "VkPhysicalDevice"):
            level = 1
        else:
            level = 2
        if target in BY_HAND:
            table.append((name, level, f"h_{target}"))
            continue
        words = []
        for kind, p, decl in params:
            pointer = "*" in decl or "[" in decl
            if kind == "VkAllocationCallbacks":
                words.append("0")
            elif kind in dispatchable:
                if pointer:
                    sys.exit(f"{name}: array of {kind} has to be written by hand")
                words.append(f"real({p})")
            elif kind == "float" and not pointer:
                words.append(f"float_bits({p})")
            elif kind in structs and not pointer:
                sys.exit(f"{name}: {kind} by value")
            else:
                words.append(f"(uint64_t)({p})")
        if len(words) > 16:
            sys.exit(f"{name}: {len(words)} parameters")
        declaration = ", ".join(d for _, _, d in params)
        function = f"FN({params[0][1]}, {index})" if level else f"global_fn({index})"
        call = f"host_call({function}, a)"
        body = f"{call};" if result == "void" else f"return ({result}){call};"
        out.append(
            f"static VKAPI_ATTR {result} VKAPI_CALL t_{name}({declaration}) "
            f"{{ uint64_t a[16] = {{{', '.join(words)}}}; {body} }}"
        )
        table.append((name, level, f"t_{name}"))

    out.append("")
    out.append(f"#define COMMANDS {len(table)}")
    out.append("static const struct command commands[COMMANDS] = {")
    out.extend(f'    {{"{n}", {level}, (PFN_vkVoidFunction){f}}},' for n, level, f in table)
    out.append("};")
    for kind, names in extensions.items():
        out.append(f"static const char *const {kind}_extensions[] = {{")
        out.extend(f'    "{n}",' for n in names)
        out.append("};")
    target = pathlib.Path(__file__).with_name("thunks.c")
    target.write_text("\n".join(out) + "\n", newline="\n")
    print(f"{len(table)} commands, {sum(map(len, extensions.values()))} extensions")


main(sys.argv[1])
