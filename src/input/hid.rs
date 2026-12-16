//! The side of `elfo.exe` for the controllers XInput does not know: their HID reports, read and
//! parsed with `hid.dll`. Each device has a thread that reads it until it is unplugged.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    GUID_DEVINTERFACE_HID, HIDD_ATTRIBUTES, HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_STATUS_SUCCESS,
    HIDP_VALUE_CAPS,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use super::desc::{Desc, State};
use super::usage::{self, Control, Sony, To};

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
/// `HidP_Input`.
const INPUT: i32 = 0;
/// How often the list of devices is read again.
const RESCAN: Duration = Duration::from_millis(500);

type Preparsed = isize;
type Text = unsafe extern "system" fn(HANDLE, *mut c_void, u32) -> u8;

/// The functions of `hid.dll` and `cfgmgr32.dll`, loaded here so no guest process carries them.
struct Api {
    attributes: unsafe extern "system" fn(HANDLE, *mut HIDD_ATTRIBUTES) -> u8,
    preparsed: unsafe extern "system" fn(HANDLE, *mut Preparsed) -> u8,
    free_preparsed: unsafe extern "system" fn(Preparsed) -> u8,
    manufacturer: Text,
    product: Text,
    set_output: unsafe extern "system" fn(HANDLE, *const u8, u32) -> u8,
    caps: unsafe extern "system" fn(Preparsed, *mut HIDP_CAPS) -> i32,
    button_caps: unsafe extern "system" fn(i32, *mut HIDP_BUTTON_CAPS, *mut u16, Preparsed) -> i32,
    value_caps: unsafe extern "system" fn(i32, *mut HIDP_VALUE_CAPS, *mut u16, Preparsed) -> i32,
    usages: unsafe extern "system" fn(
        i32,
        u16,
        u16,
        *mut u16,
        *mut u32,
        Preparsed,
        *const u8,
        u32,
    ) -> i32,
    value:
        unsafe extern "system" fn(i32, u16, u16, u16, *mut u32, Preparsed, *const u8, u32) -> i32,
    list_size: unsafe extern "system" fn(*mut u32, *const c_void, *const u16, u32) -> u32,
    list: unsafe extern "system" fn(*const c_void, *const u16, *mut u16, u32, u32) -> u32,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

// The type of each function is that of the field it fills.
#[allow(clippy::missing_transmute_annotations)]
fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: system DLLs and their functions, with their documented signatures.
        unsafe {
            let hid = LoadLibraryW(wide("hid.dll").as_ptr());
            let cm = LoadLibraryW(wide("cfgmgr32.dll").as_ptr());
            if hid.is_null() || cm.is_null() {
                return None;
            }
            macro_rules! get {
                ($dll:expr, $name:literal) => {
                    std::mem::transmute(GetProcAddress($dll, concat!($name, "\0").as_ptr())?)
                };
            }
            Some(Api {
                attributes: get!(hid, "HidD_GetAttributes"),
                preparsed: get!(hid, "HidD_GetPreparsedData"),
                free_preparsed: get!(hid, "HidD_FreePreparsedData"),
                manufacturer: get!(hid, "HidD_GetManufacturerString"),
                product: get!(hid, "HidD_GetProductString"),
                set_output: get!(hid, "HidD_SetOutputReport"),
                caps: get!(hid, "HidP_GetCaps"),
                button_caps: get!(hid, "HidP_GetButtonCaps"),
                value_caps: get!(hid, "HidP_GetValueCaps"),
                usages: get!(hid, "HidP_GetUsages"),
                value: get!(hid, "HidP_GetUsageValue"),
                list_size: get!(cm, "CM_Get_Device_Interface_List_SizeW"),
                list: get!(cm, "CM_Get_Device_Interface_ListW"),
            })
        }
    })
    .as_ref()
}

struct Handle(HANDLE);

// SAFETY: a file handle may be used from any thread.
unsafe impl Send for Handle {}
// SAFETY: as above.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: owned by this value.
        unsafe { CloseHandle(self.0) };
    }
}

fn open_path(path: &[u16], access: u32) -> Option<Handle> {
    // SAFETY: a terminated path.
    let h = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    (h != INVALID_HANDLE_VALUE).then(|| Handle(h))
}

/// How one value of a report is read.
struct Value {
    control: Control,
    collection: u16,
    bits: u16,
    signed: bool,
    to: To,
}

pub struct Device {
    pub desc: Desc,
    state: Mutex<State>,
    gone: AtomicBool,
    /// Writes go through their own handle: the reading one is busy.
    output: Option<Handle>,
    output_length: usize,
    sequence: AtomicU8,
}

struct Reports {
    input: Handle,
    preparsed: Preparsed,
    length: usize,
    buttons: Vec<(Control, usize)>,
    values: Vec<Value>,
}

/// A value the device reports: control, logical range, link collection and size in bits.
type Found = (Control, i32, i32, u16, u16);

/// The buttons and values of the input reports.
///
/// # Safety
/// `preparsed` and `caps` are those of one open device.
unsafe fn controls(
    api: &Api,
    preparsed: Preparsed,
    caps: &HIDP_CAPS,
) -> (Vec<Control>, Vec<Found>) {
    let mut buttons = Vec::new();
    let mut values = Vec::new();
    // SAFETY: arrays of the sizes the device gave; `IsRange` says which member of a union is set.
    unsafe {
        let mut n = caps.NumberInputButtonCaps;
        let mut list: Vec<HIDP_BUTTON_CAPS> = vec![std::mem::zeroed(); n.into()];
        if n > 0
            && (api.button_caps)(INPUT, list.as_mut_ptr(), &mut n, preparsed) == HIDP_STATUS_SUCCESS
        {
            for c in &list[..n.into()] {
                let (first, last) = if c.IsRange != 0 {
                    (c.Anonymous.Range.UsageMin, c.Anonymous.Range.UsageMax)
                } else {
                    (c.Anonymous.NotRange.Usage, c.Anonymous.NotRange.Usage)
                };
                buttons.extend((first..=last).take(128).map(|usage| Control {
                    page: c.UsagePage,
                    usage,
                }));
            }
        }
        let mut n = caps.NumberInputValueCaps;
        let mut list: Vec<HIDP_VALUE_CAPS> = vec![std::mem::zeroed(); n.into()];
        if n > 0
            && (api.value_caps)(INPUT, list.as_mut_ptr(), &mut n, preparsed) == HIDP_STATUS_SUCCESS
        {
            for c in &list[..n.into()] {
                let (first, last) = if c.IsRange != 0 {
                    (c.Anonymous.Range.UsageMin, c.Anonymous.Range.UsageMax)
                } else {
                    (c.Anonymous.NotRange.Usage, c.Anonymous.NotRange.Usage)
                };
                let bits = c.BitSize.min(32);
                let (min, mut max) = (c.LogicalMin, c.LogicalMax);
                // An unsigned range written with its top bit set.
                if max < min && bits < 32 {
                    max &= ((1i64 << bits) - 1) as i32;
                }
                for usage in (first..=last).take(64) {
                    let control = Control {
                        page: c.UsagePage,
                        usage,
                    };
                    values.push((control, min, max, c.LinkCollection, bits));
                }
            }
        }
    }
    (buttons, values)
}

/// Opens a HID interface if it is a joystick XInput does not show.
fn open_device(path: &[u16]) -> Option<Arc<Device>> {
    let api = api()?;
    let text = String::from_utf16_lossy(path).to_ascii_lowercase();
    // `IG_` marks the HID side of an XInput controller.
    if text.contains("&ig_") {
        return None;
    }
    let output = open_path(path, GENERIC_READ | GENERIC_WRITE);
    let input = open_path(path, GENERIC_READ)?;
    let mut preparsed = 0;
    // SAFETY: an open HID handle and output structures.
    unsafe {
        if (api.preparsed)(input.0, &mut preparsed) == 0 {
            return None;
        }
        let mut caps: HIDP_CAPS = std::mem::zeroed();
        if (api.caps)(preparsed, &mut caps) != HIDP_STATUS_SUCCESS
            || caps.UsagePage != usage::DESKTOP
            || !matches!(
                caps.Usage,
                usage::JOYSTICK | usage::GAMEPAD | usage::MULTI_AXIS
            )
        {
            (api.free_preparsed)(preparsed);
            return None;
        }
        let mut attributes: HIDD_ATTRIBUTES = std::mem::zeroed();
        attributes.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
        (api.attributes)(input.0, &mut attributes);
        let string = |f: Text| {
            let mut buf = [0u16; 128];
            if f(input.0, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32) == 0 {
                return String::new();
            }
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..n]).trim().to_string()
        };
        // As `usbhid` names a device: the maker and the product.
        let name = [string(api.manufacturer), string(api.product)]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let bluetooth = text.contains("{00001124") || text.contains("{00001812");
        let (buttons, values) = controls(api, preparsed, &caps);
        let described = usage::Device {
            name,
            bus: if bluetooth { 5 } else { 3 },
            vendor: attributes.VendorID,
            product: attributes.ProductID,
            version: if bluetooth {
                attributes.VersionNumber
            } else {
                0x0111
            },
            application: caps.Usage,
            buttons,
            values: values.iter().map(|v| (v.0, v.1, v.2)).collect(),
        };
        let (desc, to) = usage::map(&described);
        let reports = Reports {
            input,
            preparsed,
            length: caps.InputReportByteLength.into(),
            buttons: to
                .iter()
                .filter_map(|&(control, to)| match to {
                    To::Key(key) => Some((control, key)),
                    _ => None,
                })
                .collect(),
            values: to
                .iter()
                .filter(|t| !matches!(t.1, To::Key(_)))
                .filter_map(|&(control, to)| {
                    let v = values.iter().find(|v| v.0 == control)?;
                    Some(Value {
                        control,
                        collection: v.3,
                        bits: v.4,
                        signed: v.1 < 0,
                        to,
                    })
                })
                .collect(),
        };
        // Until the first report, sticks are in the middle and nothing is held.
        let state = State {
            keys: 0,
            axes: desc
                .axes
                .iter()
                .map(|a| ((i64::from(a.min) + i64::from(a.max)) / 2) as i32)
                .collect(),
        };
        let device = Arc::new(Device {
            desc,
            state: Mutex::new(state),
            gone: AtomicBool::new(false),
            output,
            output_length: caps.OutputReportByteLength.into(),
            sequence: AtomicU8::new(0),
        });
        let fed = device.clone();
        std::thread::spawn(move || fed.read(reports));
        Some(device)
    }
}

/// The CRC-32 Sony's pads close a Bluetooth report with, the transaction header included.
fn crc32(data: &[u8]) -> u32 {
    !std::iter::once(&0xa2)
        .chain(data)
        .fold(!0u32, |mut crc, &b| {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = crc >> 1 ^ 0xedb8_8320 & (crc & 1).wrapping_neg();
            }
            crc
        })
}

/// The output report that sets the motors of a Sony pad.
fn rumble_report(kind: Sony, bluetooth: bool, sequence: u8, strong: u8, weak: u8) -> Vec<u8> {
    let (length, head): (usize, &[u8]) = match (kind, bluetooth) {
        (Sony::DualShock4, false) => (32, &[0x05, 0x01, 0, 0]),
        (Sony::DualShock4, true) => (78, &[0x11, 0xc0, 0, 0x01, 0, 0]),
        (Sony::DualSense, false) => (48, &[0x02, 0x03, 0]),
        (Sony::DualSense, true) => (78, &[0x31, 0, 0x10, 0x03, 0]),
    };
    let mut report = vec![0; length];
    report[..head.len()].copy_from_slice(head);
    report[head.len()] = weak;
    report[head.len() + 1] = strong;
    if bluetooth {
        if kind == Sony::DualSense {
            report[1] = sequence << 4;
        }
        let crc = crc32(&report[..length - 4]).to_le_bytes();
        report[length - 4..].copy_from_slice(&crc);
    }
    report
}

impl Device {
    /// What it holds now; `None` once unplugged.
    pub fn state(&self) -> Option<State> {
        (!self.gone.load(Ordering::Acquire))
            .then(|| self.state.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    pub fn rumble(&self, strong: u16, weak: u16) {
        let (Some(kind), Some(output), Some(api)) = (
            usage::sony(self.desc.vendor, self.desc.product),
            &self.output,
            api(),
        ) else {
            return;
        };
        let bluetooth = self.desc.bus == 5;
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let mut report = rumble_report(
            kind,
            bluetooth,
            sequence,
            (strong >> 8) as u8,
            (weak >> 8) as u8,
        );
        report.resize(report.len().max(self.output_length), 0);
        // SAFETY: the report and its length.
        unsafe {
            if bluetooth {
                (api.set_output)(output.0, report.as_ptr(), report.len() as u32);
            } else {
                let mut written = 0;
                WriteFile(
                    output.0,
                    report.as_ptr(),
                    report.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                );
            }
        }
    }

    /// Reads the reports until the device is unplugged.
    fn read(&self, reports: Reports) {
        let Some(api) = api() else { return };
        let mut report = vec![0u8; reports.length.max(1)];
        let mut pages: Vec<u16> = reports.buttons.iter().map(|b| b.0.page).collect();
        pages.sort_unstable();
        pages.dedup();
        loop {
            let mut n = 0;
            // SAFETY: the buffer and its length.
            let ok = unsafe {
                ReadFile(
                    reports.input.0,
                    report.as_mut_ptr(),
                    report.len() as u32,
                    &mut n,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || n == 0 {
                break;
            }
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for &page in &pages {
                let mut held = [0u16; 256];
                let mut count = held.len() as u32;
                // SAFETY: a report of the device, the buffer of usages and its length.
                let status = unsafe {
                    (api.usages)(
                        INPUT,
                        page,
                        0,
                        held.as_mut_ptr(),
                        &mut count,
                        reports.preparsed,
                        report.as_ptr(),
                        n,
                    )
                };
                // Another report id carries these buttons.
                if status != HIDP_STATUS_SUCCESS {
                    continue;
                }
                let held = &held[..count as usize];
                for &(control, key) in reports.buttons.iter().filter(|b| b.0.page == page) {
                    if held.contains(&control.usage) {
                        state.keys |= 1 << key;
                    } else {
                        state.keys &= !(1 << key);
                    }
                }
            }
            for v in &reports.values {
                let mut raw = 0;
                // SAFETY: a report of the device and an output value.
                let status = unsafe {
                    (api.value)(
                        INPUT,
                        v.control.page,
                        v.collection,
                        v.control.usage,
                        &mut raw,
                        reports.preparsed,
                        report.as_ptr(),
                        n,
                    )
                };
                if status != HIDP_STATUS_SUCCESS {
                    continue;
                }
                let shift = 32 - u32::from(v.bits.clamp(1, 32));
                let value = if v.signed {
                    (raw << shift) as i32 >> shift
                } else {
                    raw as i32
                };
                match v.to {
                    To::Axis(a) => state.axes[a] = value,
                    To::Hat(a, min, max) => {
                        state.axes[a..a + 2].copy_from_slice(&usage::hat(value, min, max));
                    }
                    To::Key(_) => {}
                }
            }
            *self.state.lock().unwrap_or_else(|e| e.into_inner()) = state;
        }
        self.gone.store(true, Ordering::Release);
        // SAFETY: the data of this thread's device, used by nothing else.
        unsafe { (api.free_preparsed)(reports.preparsed) };
    }
}

/// The HID interfaces present.
fn paths() -> Vec<Vec<u16>> {
    let Some(api) = api() else {
        return Vec::new();
    };
    let guid = GUID_DEVINTERFACE_HID;
    let guid = (&raw const guid).cast();
    let mut length = 0;
    // SAFETY: the class and an output length, then a buffer of that length.
    unsafe {
        if (api.list_size)(&mut length, guid, std::ptr::null(), 0) != 0 {
            return Vec::new();
        }
        let mut list = vec![0u16; length as usize];
        if (api.list)(guid, std::ptr::null(), list.as_mut_ptr(), length, 0) != 0 {
            return Vec::new();
        }
        list.split(|&c| c == 0)
            .filter(|p| !p.is_empty())
            .map(|p| p.iter().copied().chain([0]).collect())
            .collect()
    }
}

struct Known {
    at: Instant,
    /// Every interface seen, with its device if it is a joystick.
    all: Vec<(Vec<u16>, Option<Arc<Device>>)>,
}

/// The joysticks plugged in now.
pub fn devices() -> Vec<Arc<Device>> {
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if known.as_ref().is_none_or(|k| k.at.elapsed() >= RESCAN) {
        let mut before = known.take().map(|k| k.all).unwrap_or_default();
        let all = paths()
            .into_iter()
            .map(|path| {
                let old = before.iter().position(|b| b.0 == path);
                let device = match old.map(|at| before.swap_remove(at).1) {
                    // Replugged under the same name before the list was read.
                    Some(Some(d)) if d.gone.load(Ordering::Acquire) => open_device(&path),
                    Some(d) => d,
                    None => open_device(&path),
                };
                (path, device)
            })
            .collect();
        *known = Some(Known {
            at: Instant::now(),
            all,
        });
    }
    known
        .iter()
        .flat_map(|k| &k.all)
        .filter_map(|d| d.1.clone())
        .filter(|d| !d.gone.load(Ordering::Acquire))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the descriptors of the HID devices of this machine, whatever they are: the
    /// functions of the system are loaded and its structures fit.
    #[test]
    fn the_descriptors_of_this_machine_are_read() {
        let api = api().unwrap();
        for path in paths() {
            // No access is needed to ask what a device is, even a keyboard.
            let Some(device) = open_path(&path, 0) else {
                continue;
            };
            let mut preparsed = 0;
            // SAFETY: an open HID handle and output structures.
            unsafe {
                if (api.preparsed)(device.0, &mut preparsed) == 0 {
                    continue;
                }
                let mut caps: HIDP_CAPS = std::mem::zeroed();
                assert_eq!((api.caps)(preparsed, &mut caps), HIDP_STATUS_SUCCESS);
                let (buttons, values) = controls(api, preparsed, &caps);
                eprintln!(
                    "usage {}:{}: {} buttons, {} values",
                    caps.UsagePage,
                    caps.Usage,
                    buttons.len(),
                    values.len()
                );
                (api.free_preparsed)(preparsed);
            }
        }
    }

    #[test]
    fn sony_rumble_reports_end_as_the_pad_expects() {
        let report = rumble_report(Sony::DualSense, true, 2, 200, 100);
        assert_eq!(report.len(), 78);
        assert_eq!(&report[..7], [0x31, 0x20, 0x10, 0x03, 0, 100, 200]);
        assert_eq!(report[74..], crc32(&report[..74]).to_le_bytes());
        let usb = rumble_report(Sony::DualShock4, false, 0, 200, 100);
        assert_eq!(&usb[..6], [0x05, 0x01, 0, 0, 100, 200]);
    }
}
