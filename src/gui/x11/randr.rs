//! The RandR extension: the screen is one output on one controller, with the sizes of common
//! monitors. A program may choose another size, and the screen follows the resolution of Windows.

use super::requests::reply;
use super::*;
use x11rb_protocol::protocol::{randr, render};

pub const RANDR: u8 = 135;
/// ScreenChangeNotify; RRNotify is the next one.
pub const RANDR_EVENT: u8 = 75;
/// BadOutput, BadCrtc, BadMode and BadProvider.
pub const RANDR_ERROR: u8 = 155;
const BAD_CRTC: u8 = RANDR_ERROR + 1;
const BAD_MODE: u8 = RANDR_ERROR + 2;
const BAD_PROVIDER: u8 = RANDR_ERROR + 3;

const CRTC: u32 = 0x40;
const OUTPUT: u32 = 0x41;
const FIRST_MODE: u32 = 0x100;
const NAME: &str = "elfo-0";
/// The core error of a name that does not exist.
const BAD_NAME: u8 = 15;
const GAMMA: usize = 256;
/// The largest side of a screen: that of the windows the server shows.
const MAX_SIDE: u16 = 16384;

/// Events a program may ask for.
const SCREEN_CHANGE: u16 = 1;
const CRTC_CHANGE: u16 = 2;
const OUTPUT_CHANGE: u16 = 4;

/// The sizes offered when the screen holds them.
const SIZES: [(u16, u16); 14] = [
    (3840, 2160),
    (2560, 1440),
    (1920, 1200),
    (1920, 1080),
    (1680, 1050),
    (1600, 900),
    (1440, 900),
    (1366, 768),
    (1280, 1024),
    (1280, 800),
    (1280, 720),
    (1024, 768),
    (800, 600),
    (640, 480),
];

struct Mode {
    id: u32,
    w: u16,
    h: u16,
    name: Vec<u8>,
    /// Made by a program, which may destroy it.
    made: bool,
}

impl Mode {
    fn info(&self) -> randr::ModeInfo {
        randr::ModeInfo {
            id: self.id,
            width: self.w,
            height: self.h,
            // 60 times a second, with no blanking.
            dot_clock: u32::from(self.w) * u32::from(self.h) * 60,
            hsync_start: self.w,
            hsync_end: self.w,
            htotal: self.w,
            hskew: 0,
            vsync_start: self.h,
            vsync_end: self.h,
            vtotal: self.h,
            name_len: self.name.len() as u16,
            mode_flags: 0u32.into(),
        }
    }
}

#[derive(Default)]
pub struct State {
    modes: Vec<Mode>,
    next_mode: u32,
    /// The mode of the controller; 0 while it is off.
    mode: u32,
    /// The mode of the monitor of Windows.
    preferred: u32,
    /// (client, window, events) of those that asked to be told of changes.
    selected: Vec<(usize, u32, u16)>,
    primary: u32,
    monitors: Vec<randr::MonitorInfo>,
    properties: HashMap<u32, Property>,
    gamma: Option<[Vec<u16>; 3]>,
    changed: u32,
}

impl State {
    /// The controller of a screen of this size.
    pub(super) fn new(screen: (i32, i32)) -> State {
        let mut state = State {
            next_mode: FIRST_MODE,
            ..State::default()
        };
        let (w, h) = (screen.0 as u16, screen.1 as u16);
        state.mode = state.offer(w, h);
        state.preferred = state.mode;
        state.primary = OUTPUT;
        for (sw, sh) in SIZES {
            if sw <= w && sh <= h {
                state.offer(sw, sh);
            }
        }
        state
    }

    /// The mode of a size, made if there is none.
    fn offer(&mut self, w: u16, h: u16) -> u32 {
        if let Some(m) = self.modes.iter().find(|m| (m.w, m.h) == (w, h)) {
            return m.id;
        }
        self.add(w, h, format!("{w}x{h}").into_bytes(), false)
    }

    fn add(&mut self, w: u16, h: u16, name: Vec<u8>, made: bool) -> u32 {
        let id = self.next_mode;
        self.next_mode += 1;
        self.modes.push(Mode {
            id,
            w,
            h,
            name,
            made,
        });
        id
    }

    fn find(&self, id: u32) -> Option<&Mode> {
        self.modes.iter().find(|m| m.id == id)
    }

    pub(super) fn forget_client(&mut self, client: usize) {
        self.selected.retain(|s| s.0 != client);
    }

    pub(super) fn forget_window(&mut self, window: u32) {
        self.selected.retain(|s| s.1 != window);
    }
}

fn need_crtc(id: u32) -> Result {
    if id == CRTC {
        Ok(())
    } else {
        Err(Error(BAD_CRTC, id))
    }
}

fn need_output(id: u32) -> Result {
    if id == OUTPUT {
        Ok(())
    } else {
        Err(Error(RANDR_ERROR, id))
    }
}

/// A ramp of colours that changes nothing.
fn ramp() -> Vec<u16> {
    (0..GAMMA)
        .map(|i| (i * 65535 / (GAMMA - 1)) as u16)
        .collect()
}

const IDENTITY: render::Transform = render::Transform {
    matrix11: 0x10000,
    matrix12: 0,
    matrix13: 0,
    matrix21: 0,
    matrix22: 0x10000,
    matrix23: 0,
    matrix31: 0,
    matrix32: 0,
    matrix33: 0x10000,
};

impl X11 {
    /// Gives the screen another size, and tells who watches it.
    fn resize_screen(&mut self, w: i32, h: i32) {
        let had = self.screen;
        if had == (w, h) {
            return;
        }
        self.screen = (w, h);
        let desktop = self.desktop;
        if let Some(root) = self.window_mut(ROOT) {
            (root.w, root.h) = (w, h);
            if desktop {
                root.img.resize(w, h);
            }
        }
        if desktop {
            self.clear_resized(ROOT, had);
            self.damage_all(ROOT);
        }
        let at = self.input.root;
        self.input.root = (at.0.min(w - 1), at.1.min(h - 1));
        self.configure_notify(ROOT, false);
        self.pointer_moved_under();
    }

    /// The size of the controller: that of its mode.
    fn crtc_size(&self) -> (u16, u16) {
        self.randr
            .find(self.randr.mode)
            .map_or((0, 0), |m| (m.w, m.h))
    }

    /// Tells of a change of the screen or of its controller.
    fn screen_changed(&mut self) {
        self.randr.changed = self.now();
        let time = self.randr.changed;
        let (width, height) = (self.screen.0 as u16, self.screen.1 as u16);
        let (mwidth, mheight) = (millimeters(self.screen.0), millimeters(self.screen.1));
        let (crtc_width, crtc_height) = self.crtc_size();
        let mode = self.randr.mode;
        let size_id = self.size_id();
        for (client, window, mask) in self.randr.selected.clone() {
            if mask & SCREEN_CHANGE != 0 {
                let event = randr::ScreenChangeNotifyEvent {
                    response_type: RANDR_EVENT,
                    rotation: randr::Rotation::ROTATE0,
                    sequence: 0,
                    timestamp: time,
                    config_timestamp: time,
                    root: ROOT,
                    request_window: window,
                    size_id,
                    subpixel_order: render::SubPixel::UNKNOWN,
                    width,
                    height,
                    mwidth,
                    mheight,
                };
                self.event(client, event.into());
            }
            if mask & CRTC_CHANGE != 0 {
                let event = randr::NotifyEvent {
                    response_type: RANDR_EVENT + 1,
                    sub_code: randr::Notify::CRTC_CHANGE,
                    sequence: 0,
                    u: randr::CrtcChange {
                        timestamp: time,
                        window,
                        crtc: CRTC,
                        mode,
                        rotation: randr::Rotation::ROTATE0,
                        x: 0,
                        y: 0,
                        width: crtc_width,
                        height: crtc_height,
                    }
                    .into(),
                };
                self.event(client, event.into());
            }
            if mask & OUTPUT_CHANGE != 0 {
                let event = randr::NotifyEvent {
                    response_type: RANDR_EVENT + 1,
                    sub_code: randr::Notify::OUTPUT_CHANGE,
                    sequence: 0,
                    u: randr::OutputChange {
                        timestamp: time,
                        config_timestamp: time,
                        window,
                        output: OUTPUT,
                        crtc: if mode == 0 { 0 } else { CRTC },
                        mode,
                        rotation: randr::Rotation::ROTATE0,
                        connection: randr::Connection::CONNECTED,
                        subpixel_order: render::SubPixel::UNKNOWN,
                    }
                    .into(),
                };
                self.event(client, event.into());
            }
        }
    }

    /// The monitor of Windows has another resolution.
    pub fn screen_of_windows(&mut self, w: i32, h: i32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let (w, h) = (w.min(MAX_SIDE.into()), h.min(MAX_SIDE.into()));
        let mode = self.randr.offer(w as u16, h as u16);
        if mode == self.randr.preferred {
            return;
        }
        self.randr.preferred = mode;
        self.randr.mode = mode;
        self.resize_screen(w, h);
        self.screen_changed();
    }

    /// Where the size of the screen is in the list of RandR 1.1.
    fn size_id(&self) -> u16 {
        let size = self.crtc_size();
        self.randr
            .modes
            .iter()
            .position(|m| (m.w, m.h) == size)
            .unwrap_or(0) as u16
    }

    fn crtc_info(&self) -> randr::GetCrtcInfoReply {
        let (width, height) = self.crtc_size();
        let on = self.randr.mode != 0;
        randr::GetCrtcInfoReply {
            status: randr::SetConfig::SUCCESS,
            sequence: 0,
            length: 0,
            timestamp: self.randr.changed,
            x: 0,
            y: 0,
            width,
            height,
            mode: self.randr.mode,
            rotation: randr::Rotation::ROTATE0,
            rotations: randr::Rotation::ROTATE0,
            outputs: if on { vec![OUTPUT] } else { Vec::new() },
            possible: vec![OUTPUT],
        }
    }

    pub(super) fn randr_request(&mut self, i: usize, request: Request<'_>) -> Result {
        use Request as R;
        let time = self.randr.changed;
        match request {
            R::RandrQueryVersion(r) => {
                let (major_version, minor_version) = if (r.major_version, r.minor_version) < (1, 5)
                {
                    (r.major_version, r.minor_version)
                } else {
                    (1, 5)
                };
                reply!(
                    self,
                    i,
                    randr::QueryVersionReply {
                        major_version,
                        minor_version,
                    }
                );
            }
            R::RandrSelectInput(r) => {
                self.need_window(r.window)?;
                self.randr.selected.retain(|s| (s.0, s.1) != (i, r.window));
                let mask = u16::from(r.enable);
                if mask != 0 {
                    self.randr.selected.push((i, r.window, mask));
                }
            }
            R::RandrGetScreenSizeRange(r) => {
                self.need_window(r.window)?;
                reply!(
                    self,
                    i,
                    randr::GetScreenSizeRangeReply {
                        min_width: 8,
                        min_height: 8,
                        max_width: MAX_SIDE,
                        max_height: MAX_SIDE,
                    }
                );
            }
            R::RandrSetScreenSize(r) => {
                self.need_window(r.window)?;
                if r.width < 8 || r.height < 8 || r.width > MAX_SIDE || r.height > MAX_SIDE {
                    return Err(Error(VALUE, r.width.into()));
                }
                self.resize_screen(r.width.into(), r.height.into());
                self.screen_changed();
            }
            R::RandrGetScreenResources(r) => {
                self.need_window(r.window)?;
                let (modes, names) = self.mode_list();
                reply!(
                    self,
                    i,
                    randr::GetScreenResourcesReply {
                        timestamp: time,
                        config_timestamp: time,
                        crtcs: vec![CRTC],
                        outputs: vec![OUTPUT],
                        modes,
                        names,
                    }
                );
            }
            R::RandrGetScreenResourcesCurrent(r) => {
                self.need_window(r.window)?;
                let (modes, names) = self.mode_list();
                reply!(
                    self,
                    i,
                    randr::GetScreenResourcesCurrentReply {
                        timestamp: time,
                        config_timestamp: time,
                        crtcs: vec![CRTC],
                        outputs: vec![OUTPUT],
                        modes,
                        names,
                    }
                );
            }
            R::RandrGetOutputInfo(r) => {
                need_output(r.output)?;
                let (mm_width, mm_height) = (
                    millimeters(self.screen.0).into(),
                    millimeters(self.screen.1).into(),
                );
                // The preferred mode comes first.
                let preferred = self.randr.preferred;
                let mut modes: Vec<u32> = self.randr.modes.iter().map(|m| m.id).collect();
                modes.sort_by_key(|&id| id != preferred);
                reply!(
                    self,
                    i,
                    randr::GetOutputInfoReply {
                        status: randr::SetConfig::SUCCESS,
                        timestamp: time,
                        crtc: if self.randr.mode == 0 { 0 } else { CRTC },
                        mm_width,
                        mm_height,
                        connection: randr::Connection::CONNECTED,
                        subpixel_order: render::SubPixel::UNKNOWN,
                        num_preferred: 1,
                        crtcs: vec![CRTC],
                        modes,
                        clones: Vec::new(),
                        name: NAME.into(),
                    }
                );
            }
            R::RandrGetCrtcInfo(r) => {
                need_crtc(r.crtc)?;
                let info = self.crtc_info();
                self.reply(i, &info);
            }
            R::RandrSetCrtcConfig(r) => {
                need_crtc(r.crtc)?;
                if r.mode != 0 && self.randr.find(r.mode).is_none() {
                    return Err(Error(BAD_MODE, r.mode));
                }
                for &output in r.outputs.iter() {
                    need_output(output)?;
                }
                // One monitor, at the corner of the screen and upright.
                let status = if r.x != 0
                    || r.y != 0
                    || u16::from(r.rotation) != u16::from(randr::Rotation::ROTATE0)
                {
                    randr::SetConfig::FAILED
                } else {
                    if self.randr.mode != r.mode {
                        self.randr.mode = r.mode;
                        self.screen_changed();
                    }
                    randr::SetConfig::SUCCESS
                };
                reply!(
                    self,
                    i,
                    randr::SetCrtcConfigReply {
                        status,
                        timestamp: self.randr.changed,
                    }
                );
            }
            R::RandrGetScreenInfo(r) => {
                self.need_window(r.window)?;
                let sizes: Vec<randr::ScreenSize> = self
                    .randr
                    .modes
                    .iter()
                    .map(|m| randr::ScreenSize {
                        width: m.w,
                        height: m.h,
                        mwidth: millimeters(m.w.into()),
                        mheight: millimeters(m.h.into()),
                    })
                    .collect();
                let rates = sizes
                    .iter()
                    .map(|_| randr::RefreshRates { rates: vec![60] })
                    .collect();
                reply!(
                    self,
                    i,
                    randr::GetScreenInfoReply {
                        rotations: randr::Rotation::ROTATE0,
                        root: ROOT,
                        timestamp: time,
                        config_timestamp: time,
                        size_id: self.size_id(),
                        rotation: randr::Rotation::ROTATE0,
                        rate: 60,
                        n_info: (sizes.len() * 2) as u16,
                        sizes,
                        rates,
                    }
                );
            }
            R::RandrSetScreenConfig(r) => {
                self.need_window(r.window)?;
                let Some(mode) = self.randr.modes.get(usize::from(r.size_id)) else {
                    return Err(Error(VALUE, r.size_id.into()));
                };
                let (id, w, h) = (mode.id, mode.w, mode.h);
                self.randr.mode = id;
                self.resize_screen(w.into(), h.into());
                self.screen_changed();
                reply!(
                    self,
                    i,
                    randr::SetScreenConfigReply {
                        status: randr::SetConfig::SUCCESS,
                        new_timestamp: self.randr.changed,
                        config_timestamp: self.randr.changed,
                        root: ROOT,
                        subpixel_order: render::SubPixel::UNKNOWN,
                    }
                );
            }
            R::RandrCreateMode(r) => {
                self.need_window(r.window)?;
                let (w, h) = (r.mode_info.width, r.mode_info.height);
                // The request is padded: the mode says how long the name is.
                let length = usize::from(r.mode_info.name_len).min(r.name.len());
                let name = r.name[..length].to_vec();
                if w == 0 || h == 0 || self.randr.modes.iter().any(|m| m.name == name) {
                    return Err(Error(VALUE, 0));
                }
                let mode = self.randr.add(w, h, name, true);
                reply!(self, i, randr::CreateModeReply { mode });
            }
            R::RandrDestroyMode(r) => {
                let used = r.mode == self.randr.mode;
                match self.randr.find(r.mode) {
                    Some(m) if m.made && !used => self.randr.modes.retain(|m| m.id != r.mode),
                    Some(_) => return Err(Error(MATCH, r.mode)),
                    None => return Err(Error(BAD_MODE, r.mode)),
                }
            }
            // The one output takes every mode there is.
            R::RandrAddOutputMode(r) => {
                need_output(r.output)?;
                if self.randr.find(r.mode).is_none() {
                    return Err(Error(BAD_MODE, r.mode));
                }
            }
            R::RandrDeleteOutputMode(r) => need_output(r.output)?,
            R::RandrGetOutputPrimary(r) => {
                self.need_window(r.window)?;
                reply!(
                    self,
                    i,
                    randr::GetOutputPrimaryReply {
                        output: self.randr.primary,
                    }
                );
            }
            R::RandrSetOutputPrimary(r) => {
                self.need_window(r.window)?;
                if r.output != 0 {
                    need_output(r.output)?;
                }
                self.randr.primary = r.output;
            }
            R::RandrGetMonitors(r) => {
                self.need_window(r.window)?;
                let monitors = if self.randr.monitors.is_empty() {
                    let (width, height) = (self.screen.0 as u16, self.screen.1 as u16);
                    vec![randr::MonitorInfo {
                        name: self.intern(NAME),
                        primary: self.randr.primary == OUTPUT,
                        automatic: true,
                        x: 0,
                        y: 0,
                        width,
                        height,
                        width_in_millimeters: millimeters(self.screen.0).into(),
                        height_in_millimeters: millimeters(self.screen.1).into(),
                        outputs: vec![OUTPUT],
                    }]
                } else {
                    self.randr.monitors.clone()
                };
                reply!(
                    self,
                    i,
                    randr::GetMonitorsReply {
                        timestamp: time,
                        n_outputs: monitors.iter().map(|m| m.outputs.len() as u32).sum(),
                        monitors,
                    }
                );
            }
            R::RandrSetMonitor(r) => {
                self.need_window(r.window)?;
                let monitor = r.monitorinfo;
                self.randr.monitors.retain(|m| m.name != monitor.name);
                self.randr.monitors.push(monitor);
            }
            R::RandrDeleteMonitor(r) => {
                self.need_window(r.window)?;
                let had = self.randr.monitors.len();
                self.randr.monitors.retain(|m| m.name != r.name);
                if had == self.randr.monitors.len() {
                    return Err(Error(VALUE, r.name));
                }
            }
            R::RandrListOutputProperties(r) => {
                need_output(r.output)?;
                let atoms = self.randr.properties.keys().copied().collect();
                reply!(self, i, randr::ListOutputPropertiesReply { atoms });
            }
            R::RandrQueryOutputProperty(r) => {
                need_output(r.output)?;
                if !self.randr.properties.contains_key(&r.property) {
                    return Err(Error(BAD_NAME, r.property));
                }
                self.reply(
                    i,
                    &randr::QueryOutputPropertyReply {
                        sequence: 0,
                        pending: false,
                        range: false,
                        immutable: false,
                        valid_values: Vec::new(),
                    },
                );
            }
            // No value is refused.
            R::RandrConfigureOutputProperty(r) => need_output(r.output)?,
            R::RandrChangeOutputProperty(r) => {
                need_output(r.output)?;
                let mut data = r.data.to_vec();
                if let Some(old) = self.randr.properties.get(&r.property) {
                    match u8::from(r.mode) {
                        1 => data.extend_from_slice(&old.data),
                        2 => data = [old.data.as_slice(), &data].concat(),
                        _ => {}
                    }
                }
                let property = Property {
                    kind: r.type_,
                    format: r.format,
                    data,
                };
                self.randr.properties.insert(r.property, property);
            }
            R::RandrDeleteOutputProperty(r) => {
                need_output(r.output)?;
                self.randr.properties.remove(&r.property);
            }
            R::RandrGetOutputProperty(r) => {
                need_output(r.output)?;
                let (mut format, mut type_, mut bytes_after, mut data) = (0, 0, 0, Vec::new());
                if let Some(p) = self.randr.properties.get(&r.property) {
                    (format, type_) = (p.format, p.kind);
                    if r.type_ != 0 && r.type_ != p.kind {
                        bytes_after = p.data.len() as u32;
                    } else {
                        let start = (r.long_offset as usize * 4).min(p.data.len());
                        let end = start
                            .saturating_add(r.long_length as usize * 4)
                            .min(p.data.len());
                        data = p.data[start..end].to_vec();
                        bytes_after = (p.data.len() - end) as u32;
                    }
                }
                if r.delete && bytes_after == 0 {
                    self.randr.properties.remove(&r.property);
                }
                let unit = u32::from(format / 8).max(1);
                reply!(
                    self,
                    i,
                    randr::GetOutputPropertyReply {
                        format,
                        type_,
                        bytes_after,
                        num_items: data.len() as u32 / unit,
                        data,
                    }
                );
            }
            R::RandrGetCrtcGammaSize(r) => {
                need_crtc(r.crtc)?;
                reply!(self, i, randr::GetCrtcGammaSizeReply { size: GAMMA as u16 });
            }
            R::RandrGetCrtcGamma(r) => {
                need_crtc(r.crtc)?;
                let [red, green, blue] = self
                    .randr
                    .gamma
                    .clone()
                    .unwrap_or_else(|| [ramp(), ramp(), ramp()]);
                reply!(self, i, randr::GetCrtcGammaReply { red, green, blue });
            }
            // Kept and given back; the colours of Windows stay as they are.
            R::RandrSetCrtcGamma(r) => {
                need_crtc(r.crtc)?;
                self.randr.gamma = Some([r.red.to_vec(), r.green.to_vec(), r.blue.to_vec()]);
            }
            R::RandrSetCrtcTransform(r) => {
                need_crtc(r.crtc)?;
                if r.transform.serialize() != IDENTITY.serialize() {
                    return Err(Error(VALUE, 0));
                }
            }
            R::RandrGetCrtcTransform(r) => {
                need_crtc(r.crtc)?;
                reply!(
                    self,
                    i,
                    randr::GetCrtcTransformReply {
                        pending_transform: IDENTITY,
                        has_transforms: false,
                        current_transform: IDENTITY,
                        pending_filter_name: Vec::new(),
                        pending_params: Vec::new(),
                        current_filter_name: Vec::new(),
                        current_params: Vec::new(),
                    }
                );
            }
            R::RandrGetPanning(r) => {
                need_crtc(r.crtc)?;
                reply!(
                    self,
                    i,
                    randr::GetPanningReply {
                        status: randr::SetConfig::SUCCESS,
                        timestamp: time,
                        left: 0,
                        top: 0,
                        width: 0,
                        height: 0,
                        track_left: 0,
                        track_top: 0,
                        track_width: 0,
                        track_height: 0,
                        border_left: 0,
                        border_top: 0,
                        border_right: 0,
                        border_bottom: 0,
                    }
                );
            }
            R::RandrSetPanning(r) => {
                need_crtc(r.crtc)?;
                // The screen does not pan: only turning it off succeeds.
                let status = if r.width == 0 && r.height == 0 {
                    randr::SetConfig::SUCCESS
                } else {
                    randr::SetConfig::FAILED
                };
                reply!(
                    self,
                    i,
                    randr::SetPanningReply {
                        status,
                        timestamp: time,
                    }
                );
            }
            R::RandrGetProviders(r) => {
                self.need_window(r.window)?;
                reply!(
                    self,
                    i,
                    randr::GetProvidersReply {
                        timestamp: time,
                        providers: Vec::new(),
                    }
                );
            }
            R::RandrGetProviderInfo(r) => return Err(Error(BAD_PROVIDER, r.provider)),
            R::RandrSetProviderOffloadSink(r) => return Err(Error(BAD_PROVIDER, r.provider)),
            R::RandrSetProviderOutputSource(r) => return Err(Error(BAD_PROVIDER, r.provider)),
            R::RandrListProviderProperties(r) => return Err(Error(BAD_PROVIDER, r.provider)),
            R::RandrQueryProviderProperty(r) => return Err(Error(BAD_PROVIDER, r.provider)),
            R::RandrConfigureProviderProperty(r) => return Err(Error(BAD_PROVIDER, r.provider)),
            R::RandrChangeProviderProperty(r) => return Err(Error(BAD_PROVIDER, r.provider)),
            R::RandrDeleteProviderProperty(r) => return Err(Error(BAD_PROVIDER, r.provider)),
            R::RandrGetProviderProperty(r) => return Err(Error(BAD_PROVIDER, r.provider)),
            _ => return Err(Error(IMPLEMENTATION, 0)),
        }
        Ok(())
    }

    fn mode_list(&self) -> (Vec<randr::ModeInfo>, Vec<u8>) {
        let modes = self.randr.modes.iter().map(Mode::info).collect();
        let names = self
            .randr
            .modes
            .iter()
            .flat_map(|m| m.name.iter().copied())
            .collect();
        (modes, names)
    }
}
