//! The side of `elfo.exe` for the controllers XInput does not know: their HID reports, read and
//! parsed with `hid.dll`. Each device has a thread that reads it until it is unplugged.
//! Nintendo's controllers have their own reports ([`super::switch`]), and devices of the PID
//! class play force feedback ([`super::pid`]).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    GUID_DEVINTERFACE_HID, HIDD_ATTRIBUTES, HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_LINK_COLLECTION_NODE,
    HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
    WriteFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW};

use super::desc::{Desc, State};
use super::pid::{self, Pid};
use super::sony;
use super::stream::{Stream, Touch};
use super::switch;
use super::sysfs::{self, Battery, Led};
use super::usage::{self, Control, Sony, To};

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
/// `HidP_Input`.
const INPUT: i32 = 0;
/// How often the motors of a Switch controller are told to go on, and how often to stop.
const RUMBLE_PERIOD: Duration = Duration::from_millis(50);
const RUMBLE_STOPS: u32 = 5;
/// How often the list of devices is read again.
const RESCAN: Duration = Duration::from_millis(500);

pub(super) type Preparsed = isize;
type Text = unsafe extern "system" fn(HANDLE, *mut c_void, u32) -> u8;

/// The functions of `hid.dll` and `cfgmgr32.dll`, loaded here so no guest process carries them.
pub(super) struct Api {
    attributes: unsafe extern "system" fn(HANDLE, *mut HIDD_ATTRIBUTES) -> u8,
    preparsed: unsafe extern "system" fn(HANDLE, *mut Preparsed) -> u8,
    free_preparsed: unsafe extern "system" fn(Preparsed) -> u8,
    manufacturer: Text,
    product: Text,
    serial: Text,
    set_output: unsafe extern "system" fn(HANDLE, *const u8, u32) -> u8,
    set_feature: unsafe extern "system" fn(HANDLE, *const u8, u32) -> u8,
    get_feature: unsafe extern "system" fn(HANDLE, *mut u8, u32) -> u8,
    pub(super) set_value:
        unsafe extern "system" fn(i32, u16, u16, u16, u32, Preparsed, *mut u8, u32) -> i32,
    pub(super) set_usages: unsafe extern "system" fn(
        i32,
        u16,
        u16,
        *mut u16,
        *mut u32,
        Preparsed,
        *mut u8,
        u32,
    ) -> i32,
    pub(super) link_nodes:
        unsafe extern "system" fn(*mut HIDP_LINK_COLLECTION_NODE, *mut u32, Preparsed) -> i32,
    pub(super) caps: unsafe extern "system" fn(Preparsed, *mut HIDP_CAPS) -> i32,
    pub(super) button_caps:
        unsafe extern "system" fn(i32, *mut HIDP_BUTTON_CAPS, *mut u16, Preparsed) -> i32,
    pub(super) value_caps:
        unsafe extern "system" fn(i32, *mut HIDP_VALUE_CAPS, *mut u16, Preparsed) -> i32,
    pub(super) usages: unsafe extern "system" fn(
        i32,
        u16,
        u16,
        *mut u16,
        *mut u32,
        Preparsed,
        *const u8,
        u32,
    ) -> i32,
    pub(super) value:
        unsafe extern "system" fn(i32, u16, u16, u16, *mut u32, Preparsed, *const u8, u32) -> i32,
    list_size: unsafe extern "system" fn(*mut u32, *const c_void, *const u16, u32) -> u32,
    list: unsafe extern "system" fn(*const c_void, *const u16, *mut u16, u32, u32) -> u32,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

// The type of each function is that of the field it fills.
#[allow(clippy::missing_transmute_annotations)]
pub(super) fn api() -> Option<&'static Api> {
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
                serial: get!(hid, "HidD_GetSerialNumberString"),
                set_output: get!(hid, "HidD_SetOutputReport"),
                set_feature: get!(hid, "HidD_SetFeature"),
                get_feature: get!(hid, "HidD_GetFeature"),
                set_value: get!(hid, "HidP_SetUsageValue"),
                set_usages: get!(hid, "HidP_SetUsages"),
                link_nodes: get!(hid, "HidP_GetLinkCollectionNodes"),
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
    open_with(path, access, 0)
}

fn open_with(path: &[u16], access: u32, flags: u32) -> Option<Handle> {
    // SAFETY: a terminated path.
    let h = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    (h != INVALID_HANDLE_VALUE).then(|| Handle(h))
}

/// The reports to a device of the PID class.
impl pid::Port for Handle {
    fn output(&mut self, report: &[u8]) -> bool {
        let mut written = 0;
        // SAFETY: the report and its length.
        unsafe {
            WriteFile(
                self.0,
                report.as_ptr(),
                report.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            ) != 0
                || api().is_some_and(|a| {
                    (a.set_output)(self.0, report.as_ptr(), report.len() as u32) != 0
                })
        }
    }

    fn set_feature(&mut self, report: &[u8]) -> bool {
        // SAFETY: the report and its length.
        api().is_some_and(|a| unsafe {
            (a.set_feature)(self.0, report.as_ptr(), report.len() as u32) != 0
        })
    }

    fn get_feature(&mut self, report: &mut [u8]) -> bool {
        // SAFETY: the buffer and its length.
        api().is_some_and(|a| unsafe {
            (a.get_feature)(self.0, report.as_mut_ptr(), report.len() as u32) != 0
        })
    }
}

/// A Switch controller, read and written with a time limit.
struct SwitchLink {
    input: Handle,
    output: Handle,
    event: Handle,
}

impl SwitchLink {
    fn open(path: &[u16]) -> Option<SwitchLink> {
        let input = open_with(path, GENERIC_READ, FILE_FLAG_OVERLAPPED)?;
        let output = open_with(path, GENERIC_READ | GENERIC_WRITE, FILE_FLAG_OVERLAPPED)?;
        // SAFETY: an event of its own, reset by each transfer.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        (!event.is_null()).then(|| SwitchLink {
            input,
            output,
            event: Handle(event),
        })
    }

    /// Waits for a transfer `start` begins, at most `timeout`; `Ok(None)` once it passed.
    fn finish(
        &self,
        file: HANDLE,
        timeout: Duration,
        start: impl FnOnce(&mut OVERLAPPED) -> i32,
    ) -> Result<Option<usize>, ()> {
        // SAFETY: the structure lives until the transfer is over, cancelled if need be.
        unsafe {
            let mut overlapped: OVERLAPPED = std::mem::zeroed();
            overlapped.hEvent = self.event.0;
            if start(&mut overlapped) == 0 && GetLastError() != ERROR_IO_PENDING {
                return Err(());
            }
            let mut n = 0;
            let ms = timeout.as_millis() as u32;
            if GetOverlappedResultEx(file, &overlapped, &mut n, ms, 0) != 0 {
                return Ok(Some(n as usize));
            }
            if GetLastError() != WAIT_TIMEOUT {
                return Err(());
            }
            CancelIoEx(file, &overlapped);
            // It may have ended meanwhile.
            let ended = GetOverlappedResult(file, &overlapped, &mut n, 1) != 0;
            Ok(ended.then_some(n as usize))
        }
    }
}

impl switch::Link for SwitchLink {
    fn send(&mut self, report: &[u8]) -> bool {
        let file = self.output.0;
        let sent = self.finish(file, Duration::from_millis(250), |o| {
            // SAFETY: the report and its length, which outlive the transfer.
            unsafe {
                WriteFile(
                    file,
                    report.as_ptr(),
                    report.len() as u32,
                    std::ptr::null_mut(),
                    o,
                )
            }
        });
        matches!(sent, Ok(Some(_)))
    }

    fn receive(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, ()> {
        let file = self.input.0;
        let mut report = vec![0u8; 512];
        let n = self.finish(file, timeout, |o| {
            // SAFETY: the buffer and its length, which outlive the transfer.
            unsafe {
                ReadFile(
                    file,
                    report.as_mut_ptr(),
                    report.len() as u32,
                    std::ptr::null_mut(),
                    o,
                )
            }
        })?;
        Ok(n.map(|n| {
            report.truncate(n);
            report
        }))
    }
}

/// How force feedback reaches a device.
enum Feedback {
    None,
    Sony(Sony),
    /// The strong and weak motors wanted, which the reading thread sends.
    Switch(AtomicU32),
    Pid(Mutex<Pid>),
}

/// The devices of one controller: the gamepad, its motion sensors and its touchpad.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Pad,
    Motion,
    Touch,
}

/// A device whose reports are queued for its readers.
struct Sensor {
    desc: Desc,
    stream: Mutex<Stream>,
}

impl Sensor {
    fn new(desc: Desc, state: State) -> Option<Sensor> {
        Some(Sensor {
            desc,
            stream: Mutex::new(Stream::new(state)),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Stream> {
        lock(&self.stream)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The LEDs a controller has.
enum Lights {
    None,
    Sony(sony::Lights),
    Switch(switch::Lights),
}

/// What the reading thread of a Sony pad keeps between reports.
struct SonyReader {
    /// The microphone button is held, and the microphone muted.
    mute: (bool, bool),
    calibration: sony::Calibration,
    clock: sony::Clock,
    touch: Touch,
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
    feedback: Feedback,
    /// The parsed descriptor, 0 for a device not read through it.
    preparsed: Preparsed,
    motion: Option<Sensor>,
    touch: Option<Sensor>,
    battery: Mutex<Option<Battery>>,
    lights: Mutex<Lights>,
    /// The number Nintendo's HID devices end their name with.
    instance: u32,
    /// Subcommands the reading thread of a Switch controller is to send.
    commands: Mutex<Vec<(u8, Vec<u8>)>>,
}

impl Drop for Device {
    fn drop(&mut self) {
        if let (Some(api), true) = (api(), self.preparsed != 0) {
            // SAFETY: the data of this device, which nothing uses any more.
            unsafe { (api.free_preparsed)(self.preparsed) };
        }
    }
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
        if let Some(kind) = switch::known(attributes.VendorID, attributes.ProductID) {
            (api.free_preparsed)(preparsed);
            return open_switch(path, kind, bluetooth, name, &attributes, &caps);
        }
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
        let (mut desc, to) = usage::map(&described);
        let pad = usage::sony(desc.vendor, desc.product);
        let mut reader = None;
        if let (Some(kind), Some(output)) = (pad, &output) {
            let (calibration, address) = sony_features(api, output, kind, bluetooth, &caps);
            desc.uniq = address;
            reader = Some(SonyReader {
                mute: (false, false),
                calibration,
                clock: sony::Clock::default(),
                touch: Touch::new(),
            });
        }
        let feedback = match pad {
            Some(sony) => Feedback::Sony(sony),
            None => open_pid(path, preparsed, &caps).map_or(Feedback::None, |pid| {
                desc.ff = pid.bits;
                desc.effects = pid.effects;
                Feedback::Pid(Mutex::new(pid))
            }),
        };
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
        let state = idle(&desc);
        let mut device = Device::new(desc, state, feedback);
        device.output = output;
        device.output_length = caps.OutputReportByteLength.into();
        device.preparsed = preparsed;
        if let Some(kind) = pad {
            device.add_sony(kind);
        }
        let device = Arc::new(device);
        device.show_lights();
        let fed = device.clone();
        std::thread::spawn(move || fed.read(reports, reader));
        Some(device)
    }
}

/// The force feedback of a device of the PID class.
///
/// # Safety
/// `preparsed` and `caps` are those of the device at `path`, and `preparsed` outlives the value.
unsafe fn open_pid(path: &[u16], preparsed: Preparsed, caps: &HIDP_CAPS) -> Option<Pid> {
    let port = open_path(path, GENERIC_READ | GENERIC_WRITE)?;
    // Another elfo.exe that drives the device keeps the name, and its effects with it.
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(path, &mut hash);
    let name = wide(&format!("elfo-pid-{:x}", std::hash::Hasher::finish(&hash)));
    // The handle stays open as long as the process, one for each device: a device plugged again
    // is still ours, and nobody else drove it meanwhile.
    static OWN: Mutex<Vec<(u64, bool)>> = Mutex::new(Vec::new());
    let key = std::hash::Hasher::finish(&hash);
    let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
    let first = if let Some((_, first)) = own.iter().find(|(k, _)| *k == key) {
        *first
    } else {
        // SAFETY: a terminated name.
        let first = unsafe {
            CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            GetLastError() != ERROR_ALREADY_EXISTS
        };
        own.push((key, first));
        first
    };
    drop(own);
    // SAFETY: as the caller promises.
    unsafe { Pid::new(preparsed, caps, Box::new(port), first) }
}

/// A Switch controller, taken over as `hid-nintendo` does.
fn open_switch(
    path: &[u16],
    kind: Option<switch::Kind>,
    bluetooth: bool,
    name: String,
    attributes: &HIDD_ATTRIBUTES,
    caps: &HIDP_CAPS,
) -> Option<Arc<Device>> {
    let mut link = SwitchLink::open(path)?;
    let controller = switch::Controller::start(
        &mut link,
        kind,
        bluetooth,
        caps.OutputReportByteLength.into(),
    );
    let version = if bluetooth {
        attributes.VersionNumber
    } else {
        0x0111
    };
    let desc = controller.desc(name, attributes.VendorID, attributes.ProductID, version);
    let state = State {
        axes: vec![0; desc.axes.len()],
        ..State::default()
    };
    static PLAYER: AtomicU32 = AtomicU32::new(0);
    let player = PLAYER.fetch_add(1, Ordering::Relaxed);
    let lights = switch::Lights::new(controller.kind, player);
    let motion = switch::Controller::motion_desc(&desc);
    let still = idle(&motion);
    let mut device = Device::new(desc, state, Feedback::Switch(AtomicU32::new(0)));
    device.motion = Sensor::new(motion, still);
    device.instance = player + 1;
    device.battery = Mutex::new(Some(Battery {
        status: "Discharging",
        capacity: None,
        level: Some("Unknown"),
    }));
    device.commands = Mutex::new(vec![lights.players()]);
    device.lights = Mutex::new(Lights::Switch(lights));
    let device = Arc::new(device);
    let fed = device.clone();
    std::thread::spawn(move || fed.read_switch(link, controller));
    Some(device)
}

/// The state of a device before its first report.
fn idle(desc: &Desc) -> State {
    State {
        axes: desc
            .axes
            .iter()
            .map(|a| ((i64::from(a.min) + i64::from(a.max)) / 2) as i32)
            .collect(),
        ..State::default()
    }
}

/// The sensor calibration of a Sony pad and its address. Reading the calibration also puts a
/// pad on Bluetooth into its full reports.
fn sony_features(
    api: &Api,
    device: &Handle,
    kind: Sony,
    bluetooth: bool,
    caps: &HIDP_CAPS,
) -> (sony::Calibration, String) {
    let feature = |(id, size): (u8, usize)| {
        let mut report = vec![0u8; size.max(caps.FeatureReportByteLength.into())];
        report[0] = id;
        // SAFETY: the buffer and its length.
        let ok = unsafe { (api.get_feature)(device.0, report.as_mut_ptr(), report.len() as u32) };
        (ok != 0).then_some(report)
    };
    let calibration = feature(sony::calibration_report(kind, bluetooth))
        .map(|r| sony::Calibration::parse(&r, kind, bluetooth))
        .unwrap_or_default();
    let address = sony::pairing_report(kind, bluetooth)
        .and_then(feature)
        .and_then(|r| Some(sony::address(r.get(1..7)?)))
        .unwrap_or_else(|| {
            // On Bluetooth the serial number is the address, without the colons.
            let mut text = [0u16; 32];
            let size = size_of_val(&text) as u32;
            // SAFETY: the buffer and its size.
            unsafe { (api.serial)(device.0, text.as_mut_ptr().cast(), size) };
            let digits: Vec<char> = char::decode_utf16(text)
                .map_while(|c| c.ok().filter(char::is_ascii_hexdigit))
                .collect();
            let pairs: Vec<String> = digits.chunks(2).map(|c| c.iter().collect()).collect();
            pairs.join(":").to_ascii_lowercase()
        });
    (calibration, address)
}

/// The made-up DualSense of `ELFO_GAMEPAD_TEST`: its reports are those of a real one, with a
/// finger on the touchpad pressing it while `finger` says so. `None` from `finger` unplugs it.
pub fn made_up_dualsense(finger: fn() -> Option<bool>) -> Arc<Device> {
    let control = |page, usage| Control { page, usage };
    let (mut desc, _) = usage::map(&usage::Device {
        name: "Elfo DualSense".into(),
        bus: 3,
        vendor: 0x054c,
        product: 0x0ce6,
        version: 0x0111,
        application: usage::GAMEPAD,
        buttons: (1..=14).map(|n| control(usage::BUTTON, n)).collect(),
        values: [0x30, 0x31, 0x32, 0x35, 0x33, 0x34, usage::HAT]
            .map(|n| {
                let max = if n == usage::HAT { 7 } else { 255 };
                (control(usage::DESKTOP, n), 0, max)
            })
            .to_vec(),
    });
    desc.uniq = "aa:bb:cc:dd:ee:ff".into();
    let state = idle(&desc);
    let mut device = Device::new(desc, state, Feedback::Sony(Sony::DualSense));
    device.add_sony(Sony::DualSense);
    let device = Arc::new(device);
    let fed = device.clone();
    std::thread::spawn(move || {
        let mut reader = SonyReader {
            mute: (false, false),
            calibration: sony::Calibration::default(),
            clock: sony::Clock::default(),
            touch: Touch::new(),
        };
        let mut ticks = 0u32;
        while let Some(down) = finger() {
            let mut report = vec![0u8; 64];
            report[0] = 0x01;
            // Sticks in the middle, the hat released.
            report[1..5].copy_from_slice(&[128; 4]);
            report[8] = 0x08;
            report[10] = if down { 0x02 } else { 0 };
            // Turning about x and lying flat: 1 g on y.
            for (n, v) in [983i16, 0, 0, 0, 8192, 0].into_iter().enumerate() {
                report[16 + 2 * n..18 + 2 * n].copy_from_slice(&v.to_le_bytes());
            }
            ticks = ticks.wrapping_add(12_000);
            report[28..32].copy_from_slice(&ticks.to_le_bytes());
            // One finger at (400, 300).
            report[33..37].copy_from_slice(&[u8::from(!down) << 7, 0x90, 0xc1, 0x12]);
            report[37] = 0x80;
            report[53] = 0x07;
            fed.feed_sony(&report, &mut reader);
            std::thread::sleep(Duration::from_millis(4));
        }
        fed.gone.store(true, Ordering::Release);
    });
    device
}

impl Device {
    fn new(desc: Desc, state: State, feedback: Feedback) -> Device {
        Device {
            desc,
            state: Mutex::new(state),
            gone: AtomicBool::new(false),
            output: None,
            output_length: 0,
            sequence: AtomicU8::new(0),
            feedback,
            preparsed: 0,
            motion: None,
            touch: None,
            battery: Mutex::new(None),
            lights: Mutex::new(Lights::None),
            instance: 0,
            commands: Mutex::new(Vec::new()),
        }
    }

    /// The sensors, touchpad, battery and lights of a Sony pad.
    fn add_sony(&mut self, kind: Sony) {
        static PLAYER: AtomicU32 = AtomicU32::new(0);
        let motion = sony::motion_desc(&self.desc);
        let still = idle(&motion);
        self.motion = Sensor::new(motion, still);
        self.touch = Sensor::new(sony::touch_desc(&self.desc, kind), Touch::new().state());
        self.battery = Mutex::new(Some(Battery {
            status: "Unknown",
            capacity: Some(100),
            level: None,
        }));
        let player = PLAYER.fetch_add(1, Ordering::Relaxed);
        self.lights = Mutex::new(Lights::Sony(sony::Lights::new(kind, player)));
    }

    /// The devices it has.
    pub fn parts(&self) -> impl Iterator<Item = Part> {
        [
            Some(Part::Pad),
            self.motion.as_ref().map(|_| Part::Motion),
            self.touch.as_ref().map(|_| Part::Touch),
        ]
        .into_iter()
        .flatten()
    }

    fn sensor(&self, part: Part) -> Option<&Sensor> {
        match part {
            Part::Pad => None,
            Part::Motion => self.motion.as_ref(),
            Part::Touch => self.touch.as_ref(),
        }
    }

    pub fn desc(&self, part: Part) -> &Desc {
        self.sensor(part).map_or(&self.desc, |s| &s.desc)
    }

    /// What it holds now; `None` once unplugged.
    pub fn state(&self, part: Part) -> Option<State> {
        (!self.gone.load(Ordering::Acquire)).then(|| match self.sensor(part) {
            Some(sensor) => sensor.lock().last().clone(),
            None => lock(&self.state).clone(),
        })
    }

    /// How many reports a sensor had; `None` for the gamepad, which is not queued.
    pub fn count(&self, part: Part) -> Option<u64> {
        self.sensor(part).map(|s| s.lock().count())
    }

    /// The reports of a sensor after the first `seen`, and how many there are.
    pub fn frames(&self, part: Part, seen: u64) -> Option<(Vec<State>, u64)> {
        self.sensor(part).map(|s| s.lock().since(seen))
    }

    /// The folders of the `leds` and `power_supply` classes; `input` is the number of the
    /// gamepad's input device.
    pub fn sysfs(&self, input: u32) -> Vec<sysfs::File> {
        let hid = self.hid_name();
        let leds = match &*lock(&self.lights) {
            Lights::None => Vec::new(),
            Lights::Sony(lights) => lights.leds(&format!("input{input}")),
            Lights::Switch(lights) => lights.leds(&hid),
        };
        let mut files: Vec<sysfs::File> = leds.iter().flat_map(Led::files).collect();
        if let Some(battery) = *lock(&self.battery) {
            let name = match self.feedback {
                Feedback::Switch(_) => format!("nintendo_switch_controller_battery_{hid}"),
                _ => format!("ps-controller-battery-{}", self.desc.uniq),
            };
            files.extend(battery.files(&name));
        }
        files
    }

    /// The name of its HID device: bus, maker, product and instance.
    fn hid_name(&self) -> String {
        let d = &self.desc;
        let (bus, vendor, product) = (d.bus, d.vendor, d.product);
        format!("{bus:04X}:{vendor:04X}:{product:04X}.{:04X}", self.instance)
    }

    /// Writes `file` of an LED of it, named as [`Device::sysfs`] does.
    pub fn set_led(&self, input: u32, led: &str, file: &str, values: &[u8]) -> bool {
        let hid = self.hid_name();
        match &mut *lock(&self.lights) {
            Lights::None => false,
            Lights::Sony(lights) => {
                let Some(name) = led.strip_prefix(&format!("input{input}:")) else {
                    return false;
                };
                let done = lights.set(name, file, values);
                if done {
                    self.send(lights.report(self.desc.bus == 5, self.next_sequence()));
                }
                done
            }
            Lights::Switch(lights) => {
                let command = led
                    .strip_prefix(&format!("{hid}:"))
                    .zip(values.first())
                    .filter(|_| file == "brightness")
                    .and_then(|(name, &value)| lights.set(name, value));
                let done = command.is_some();
                lock(&self.commands).extend(command);
                done
            }
        }
    }

    /// Shows the lights the driver starts a Sony pad with.
    fn show_lights(&self) {
        if let Lights::Sony(lights) = &*lock(&self.lights) {
            self.send(lights.report(self.desc.bus == 5, self.next_sequence()));
        }
    }

    fn next_sequence(&self) -> u8 {
        self.sequence.fetch_add(1, Ordering::Relaxed)
    }

    /// The force feedback of a device of the PID class.
    pub fn pid(&self) -> Option<&Mutex<Pid>> {
        match &self.feedback {
            Feedback::Pid(pid) => Some(pid),
            _ => None,
        }
    }

    /// Sets the two motors of a pad that has them.
    pub fn rumble(&self, strong: u16, weak: u16) {
        match self.feedback {
            Feedback::Switch(ref motors) => {
                motors.store(u32::from(strong) << 16 | u32::from(weak), Ordering::Relaxed);
            }
            Feedback::Sony(kind) => self.send(sony::rumble(
                kind,
                self.desc.bus == 5,
                self.next_sequence(),
                (strong >> 8) as u8,
                (weak >> 8) as u8,
            )),
            _ => {}
        }
    }

    /// Sends an output report to a Sony pad.
    fn send(&self, mut report: Vec<u8>) {
        let (Some(output), Some(api)) = (&self.output, api()) else {
            return;
        };
        report.resize(report.len().max(self.output_length), 0);
        // SAFETY: the report and its length.
        unsafe {
            if self.desc.bus == 5 {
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

    /// Takes a raw report of a Sony pad; `false` if it is not one of the full ones.
    fn feed_sony(&self, data: &[u8], reader: &mut SonyReader) -> bool {
        let Feedback::Sony(kind) = self.feedback else {
            return false;
        };
        let Some(report) = sony::Report::parse(data, kind, self.desc.bus == 5) else {
            return false;
        };
        *lock(&self.state) = report.pad(&self.desc);
        *lock(&self.battery) = Some(report.battery);
        // Each press of the microphone button mutes it or not.
        let (held, muted) = reader.mute;
        reader.mute = (report.mute, muted ^ (report.mute && !held));
        if reader.mute.1 != muted {
            let bluetooth = self.desc.bus == 5;
            self.send(sony::microphone(bluetooth, self.next_sequence(), !muted));
        }
        if let Some(motion) = &self.motion {
            motion.lock().push(State {
                axes: reader.calibration.apply(report.gyro, report.accel),
                stamp: reader.clock.advance(kind, report.ticks),
                ..State::default()
            });
        }
        if let Some(touch) = &self.touch {
            for &points in &report.touches {
                if let Some(state) = reader.touch.update(points, report.click) {
                    touch.lock().push(state);
                }
            }
        }
        true
    }

    fn read_switch(&self, mut link: SwitchLink, mut controller: switch::Controller) {
        use switch::Link;
        let Feedback::Switch(motors) = &self.feedback else {
            return;
        };
        let (mut sent, mut at, mut stops) = (0, Instant::now(), 0);
        while let Ok(report) = link.receive(Duration::from_secs(1)) {
            let Some(report) = report else { continue };
            if let Some(state) = controller.state(&report) {
                *lock(&self.state) = state;
            }
            if let Some(battery) = switch::Controller::battery(&report) {
                *lock(&self.battery) = Some(battery);
            }
            if let Some(motion) = &self.motion {
                for sample in controller.motion(&report, Instant::now()) {
                    motion.lock().push(sample);
                }
            }
            let commands = std::mem::take(&mut *lock(&self.commands));
            for (command, data) in commands {
                link.send(&controller.request(command, &data));
            }
            // The motors stop unless told to go on, and are told more than once to stop.
            let wanted = motors.load(Ordering::Relaxed);
            let again = (wanted != 0 || stops > 0) && at.elapsed() >= RUMBLE_PERIOD;
            if wanted != sent || again {
                stops = if wanted != 0 {
                    RUMBLE_STOPS
                } else {
                    stops.max(1) - 1
                };
                (sent, at) = (wanted, Instant::now());
                let data = switch::rumble((wanted >> 16) as u16, wanted as u16);
                link.send(&controller.motors(data));
            }
        }
        self.gone.store(true, Ordering::Release);
    }

    /// Reads the reports until the device is unplugged.
    fn read(&self, reports: Reports, mut sony: Option<SonyReader>) {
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
            if let Some(reader) = &mut sony
                && self.feed_sony(&report[..n as usize], reader)
            {
                continue;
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
    }
}

/// The HID interfaces present.
fn paths() -> Vec<Vec<u16>> {
    let Some(api) = api() else {
        return Vec::new();
    };
    let guid = GUID_DEVINTERFACE_HID;
    let guid = (&raw const guid).cast();
    // An interface that comes or goes between the size and the list makes the list not fit:
    // asking again is what is meant, and an empty answer would unplug every device.
    for _ in 0..4 {
        let mut length = 0;
        // SAFETY: the class and an output length, then a buffer of that length.
        unsafe {
            if (api.list_size)(&mut length, guid, std::ptr::null(), 0) != 0 {
                return Vec::new();
            }
            let mut list = vec![0u16; length as usize];
            if (api.list)(guid, std::ptr::null(), list.as_mut_ptr(), length, 0) != 0 {
                continue;
            }
            return list
                .split(|&c| c == 0)
                .filter(|p| !p.is_empty())
                .map(|p| p.iter().copied().chain([0]).collect())
                .collect();
        }
    }
    Vec::new()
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
}
