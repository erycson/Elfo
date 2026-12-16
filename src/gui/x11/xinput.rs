//! XInputExtension, version 2.3: what GTK and Qt use for the pointer (and GTK for the keyboard
//! too). There is one master pointer and one master keyboard, each with the one device behind it, and the
//! wheel comes as buttons 4 to 7.

use super::input::{ANY_MODIFIER, XiPassive};
use super::*;

pub const XINPUT: u8 = 132;
pub const XINPUT_EVENT: u8 = 90;
pub const XINPUT_ERROR: u8 = 146;
const GENERIC_EVENT: u8 = 35;

const POINTER: u16 = 2;
const KEYBOARD: u16 = 3;
const SLAVE_POINTER: u16 = 4;
const SLAVE_KEYBOARD: u16 = 5;
/// Ids that stand for more than one device.
const ALL_DEVICES: u16 = 0;
const ALL_MASTERS: u16 = 1;

/// A modifier set of XInput 2 as the core protocol writes it: bit 31 stands for any.
fn core_modifiers(set: u32) -> u16 {
    if set & 1 << 31 != 0 {
        ANY_MODIFIER
    } else {
        (set & 0xff) as u16
    }
}

/// What a client asked of one window for one device id: bit `n` is event type `n`.
pub struct Selection {
    pub client: usize,
    pub window: u32,
    pub device: u16,
    pub mask: u32,
}

/// The master device an event type is of.
fn device_of(evtype: u8) -> u16 {
    if matches!(evtype, 2 | 3 | 9 | 10) {
        KEYBOARD
    } else {
        POINTER
    }
}

impl Selection {
    pub fn takes(&self, evtype: u8) -> bool {
        let device = device_of(evtype);
        let slave = device + 2;
        self.mask & (1 << evtype) != 0
            && [ALL_DEVICES, ALL_MASTERS, device, slave].contains(&self.device)
    }
}

pub const RAW_MOTION: u8 = 17;

/// XI2's RawMotion: the movement of the two axes, as they are and accelerated (the same here).
pub(super) fn raw_motion(time: u32, dx: i32, dy: i32) -> Vec<u8> {
    let mut e = vec![GENERIC_EVENT, XINPUT, 0, 0, 9, 0, 0, 0];
    e.extend(u16::from(RAW_MOTION).to_le_bytes());
    e.extend(POINTER.to_le_bytes());
    e.extend(time.to_le_bytes());
    // No button or key.
    e.extend([0; 4]);
    e.extend(SLAVE_POINTER.to_le_bytes());
    // One word of valuators, no flags.
    e.extend([1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    // Axes 0 and 1.
    e.extend(3u32.to_le_bytes());
    for v in [dx, dy, dx, dy] {
        // 32.32 fixed point: the whole part, then the fraction.
        e.extend(v.to_le_bytes());
        e.extend([0; 4]);
    }
    e
}

/// 16.16 fixed point.
fn fixed(v: i32) -> [u8; 4] {
    (v << 16).to_le_bytes()
}

/// A device event (keys, buttons, motion) or a crossing or focus one, as XI2 lays them out.
pub(super) struct Wire {
    pub evtype: u8,
    /// Key, button, or the detail of a crossing.
    pub detail: u8,
    pub time: u32,
    pub event: u32,
    pub child: u32,
    pub root: (i32, i32),
    pub at: (i32, i32),
    /// Buttons 1 to 5 down, as in the state of the core events.
    pub buttons: u16,
    /// Base, locked and effective modifiers.
    pub mods: (u32, u32, u32),
    /// The window has the focus.
    pub focus: bool,
    pub flags: u32,
    /// The scroll axis that moved, and where it is.
    pub scroll: Option<(usize, [u8; 8])>,
}

impl Wire {
    pub fn bytes(&self) -> Vec<u8> {
        let device = device_of(self.evtype);
        let source = device + 2;
        let crossing = matches!(self.evtype, 7..=10);
        let buttons = u32::from(self.buttons >> 8) << 1;
        let mut e = vec![GENERIC_EVENT, XINPUT, 0, 0, 0, 0, 0, 0];
        e.extend(u16::from(self.evtype).to_le_bytes());
        e.extend(device.to_le_bytes());
        e.extend(self.time.to_le_bytes());
        if crossing {
            e.extend(source.to_le_bytes());
            // Mode normal.
            e.extend([0, self.detail]);
        } else {
            e.extend(u32::from(self.detail).to_le_bytes());
        }
        for v in [ROOT, self.event, self.child] {
            e.extend(v.to_le_bytes());
        }
        for v in [self.root.0, self.root.1, self.at.0, self.at.1] {
            e.extend(fixed(v));
        }
        if crossing {
            // Same screen, focus, and one word of buttons.
            e.extend([1, u8::from(self.focus), 1, 0]);
        } else {
            // Words of buttons and of valuators, the source, and the flags.
            e.extend([1, 0, u8::from(self.scroll.is_some()), 0]);
            e.extend(source.to_le_bytes());
            e.extend([0; 2]);
            e.extend(self.flags.to_le_bytes());
        }
        let (base, locked, effective) = self.mods;
        for v in [base, 0, locked, effective] {
            e.extend(v.to_le_bytes());
        }
        // One group.
        e.extend([0; 4]);
        e.extend(buttons.to_le_bytes());
        if let Some((axis, value)) = self.scroll {
            e.extend((4u32 << axis).to_le_bytes());
            e.extend(value);
        }
        let length = ((e.len() - 32) / 4) as u32;
        e[4..8].copy_from_slice(&length.to_le_bytes());
        e
    }
}

impl X11 {
    pub(super) fn xinput(&mut self, i: usize, minor: u8, body: &[u8]) -> Result {
        let half = |at: usize| {
            body.get(at..at + 2)
                .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
        };
        let whole = |at: usize| u32::from(half(at)) | u32::from(half(at + 2)) << 16;
        match minor {
            // GetExtensionVersion (XInput 1), which libXi asks first.
            1 => {
                let mut r = vec![0; 24];
                r[..5].copy_from_slice(&[2, 0, 3, 0, 1]);
                self.reply_bytes(i, 1, &r);
            }
            // ListInputDevices (XInput 1): XInput 2 is how they are listed here.
            2 => self.reply_bytes(i, 2, &[0; 24]),
            // XIQueryPointer
            40 => self.xi_query_pointer(i, whole(0)),
            // XIWarpPointer: from a window, or relative with none.
            41 => {
                let word = |at: usize| {
                    body.get(at..at + 4)
                        .and_then(|b| b.try_into().ok())
                        .map(u32::from_le_bytes)
                        .ok_or(Error(LENGTH, 0))
                };
                // Fixed point of 16.16 bits.
                let at = |at: usize| word(at).map(|v| (v as i32) >> 16);
                let base = match word(4)? {
                    0 => self.input.root,
                    id => {
                        self.need_window(id)?;
                        self.origin(id)
                    }
                };
                self.warp((base.0 + at(20)?, base.1 + at(24)?));
            }
            // SelectExtensionEvent (XInput 1), XIChangeHierarchy,
            // XISetClientPointer, XIChangeProperty, XIDeleteProperty, XIBarrierReleasePointer.
            6 | 43 | 44 | 57 | 58 | 61 => {}
            // XIAllowEvents: of the pointer, with the modes of the core protocol.
            53 => {
                if matches!(half(4), POINTER | SLAVE_POINTER) {
                    self.allow_events(i, body.get(6).copied().unwrap_or(0));
                }
            }
            // XIChangeCursor
            42 => {
                let (window, cursor) = (whole(0), whole(4));
                if let Some(w) = self.window_mut(window) {
                    w.cursor = cursor;
                    self.cursor_changed();
                }
            }
            // XIGetClientPointer
            45 => {
                let mut r = vec![0; 24];
                r[0] = 1;
                r[2..4].copy_from_slice(&POINTER.to_le_bytes());
                self.reply_bytes(i, 45, &r);
            }
            // XISelectEvents
            46 => {
                let window = whole(0);
                let mut at = 8;
                for _ in 0..half(4) {
                    let (device, words) = (half(at), usize::from(half(at + 2)));
                    let mask = if words > 0 { whole(at + 4) } else { 0 };
                    at += 4 + 4 * words;
                    self.input
                        .xi
                        .retain(|s| (s.client, s.window, s.device) != (i, window, device));
                    if mask != 0 {
                        self.input.xi.push(Selection {
                            client: i,
                            window,
                            device,
                            mask,
                        });
                    }
                }
            }
            // XIQueryVersion: the older of the program's and ours.
            47 => {
                let asked = (half(0), half(2));
                let (major, small) = asked.min((2, 3));
                let mut r = vec![0; 24];
                r[..2].copy_from_slice(&major.to_le_bytes());
                r[2..4].copy_from_slice(&small.to_le_bytes());
                self.reply_bytes(i, 47, &r);
            }
            48 => self.xi_query_device(i, half(0))?,
            // XISetFocus
            49 => self.set_focus(whole(0), 2),
            // XIGetFocus
            50 => {
                let mut r = vec![0; 24];
                r[..4].copy_from_slice(&self.focus().0.to_le_bytes());
                self.reply_bytes(i, 50, &r);
            }
            // XIGrabDevice
            51 => {
                let (window, cursor, device) = (whole(0), whole(8), half(12));
                let owner_events = body.get(16) == Some(&1);
                let mask = if half(18) > 0 { whole(20) } else { 0 };
                let status = self.xi_grab(i, window, device, owner_events, mask, cursor);
                let mut r = vec![0; 24];
                r[0] = status;
                self.reply_bytes(i, 51, &r);
            }
            // XIUngrabDevice
            52 => match half(4) {
                KEYBOARD | SLAVE_KEYBOARD => self.ungrab_keyboard(i),
                _ => self.ungrab_pointer(i),
            },
            // XIPassiveGrabDevice: none of the modifier sets failed.
            54 => {
                let (window, cursor, detail) = (whole(4), whole(8), whole(12));
                let (modifiers, words) = (half(18), usize::from(half(20)));
                let kind = body.get(22).copied().unwrap_or(0);
                // Buttons and keys; grabs of the pointer entering a window are not made.
                if let Ok(detail) = u8::try_from(detail)
                    && kind < 2
                {
                    let mask = if words > 0 { whole(28) } else { 0 };
                    for k in 0..usize::from(modifiers) {
                        let set = whole(28 + 4 * words + 4 * k);
                        self.xi_passive_grab(
                            kind == 1,
                            XiPassive {
                                client: i,
                                window,
                                detail,
                                modifiers: core_modifiers(set),
                                owner_events: body.get(25) == Some(&1),
                                mask,
                                cursor,
                                sync: body.get(23) == Some(&0),
                            },
                        );
                    }
                }
                self.reply_bytes(i, 54, &[0; 24]);
            }
            // XIPassiveUngrabDevice
            55 => {
                let (window, detail, kind) = (whole(0), whole(4), body.get(12).copied());
                if let Ok(detail) = u8::try_from(detail) {
                    for k in 0..usize::from(half(10)) {
                        let modifiers = core_modifiers(whole(16 + 4 * k));
                        match kind {
                            Some(0) => self.ungrab_button(window, detail, modifiers),
                            Some(1) => self.ungrab_key(window, detail, modifiers),
                            _ => {}
                        }
                    }
                }
            }
            // XIListProperties: none.
            56 => self.reply_bytes(i, 56, &[0; 24]),
            // XIGetProperty: there is none.
            59 => self.reply_bytes(i, 59, &[0; 24]),
            // XIGetSelectedEvents
            60 => {
                let window = whole(0);
                let mine: Vec<(u16, u32)> = self
                    .input
                    .xi
                    .iter()
                    .filter(|s| s.client == i && s.window == window)
                    .map(|s| (s.device, s.mask))
                    .collect();
                let mut r = vec![0; 24];
                r[..2].copy_from_slice(&(mine.len() as u16).to_le_bytes());
                for (device, mask) in mine {
                    r.extend(device.to_le_bytes());
                    r.extend(1u16.to_le_bytes());
                    r.extend(mask.to_le_bytes());
                }
                self.reply_bytes(i, 60, &r);
            }
            _ => return Err(Error(IMPLEMENTATION, 0)),
        }
        Ok(())
    }

    fn xi_query_pointer(&mut self, i: usize, window: u32) {
        let (x, y) = self.origin(window);
        let (rx, ry) = self.input.root;
        let child = self.child_at(window, rx - x, ry - y);
        let (held, locked, buttons) = self.input.modifiers();
        let mut r = vec![0; 0];
        for v in [ROOT, child] {
            r.extend(v.to_le_bytes());
        }
        for v in [rx, ry, rx - x, ry - y] {
            r.extend(fixed(v));
        }
        // Same screen, and one word of buttons.
        r.extend([1, 0, 1, 0]);
        for v in [held, 0, locked, (held | locked) & 0xff] {
            r.extend(v.to_le_bytes());
        }
        r.extend([0; 4]);
        r.extend((u32::from(buttons >> 8) << 1).to_le_bytes());
        self.reply_bytes(i, 40, &r);
    }

    fn xi_query_device(&mut self, i: usize, wanted: u16) -> Result {
        /// Master pointer, master keyboard, slave pointer, slave keyboard.
        const DEVICES: [(u16, u16, u16, &str); 4] = [
            (POINTER, 1, KEYBOARD, "Virtual core pointer"),
            (KEYBOARD, 2, POINTER, "Virtual core keyboard"),
            (SLAVE_POINTER, 3, POINTER, "Elfo pointer"),
            (SLAVE_KEYBOARD, 4, KEYBOARD, "Elfo keyboard"),
        ];
        let labels: Vec<u32> = [
            "Button Left",
            "Button Middle",
            "Button Right",
            "Button Wheel Up",
            "Button Wheel Down",
            "Button Horiz Wheel Left",
            "Button Horiz Wheel Right",
        ]
        .iter()
        .map(|n| self.intern(n))
        .collect();
        let axes =
            ["Rel X", "Rel Y", "Rel Vert Scroll", "Rel Horiz Scroll"].map(|n| self.intern(n));
        let scrolled = [
            [0; 8],
            [0; 8],
            self.input.scrolled(0),
            self.input.scrolled(1),
        ];
        let chosen: Vec<_> = DEVICES
            .iter()
            .filter(|d| match wanted {
                ALL_DEVICES => true,
                ALL_MASTERS => d.0 <= KEYBOARD,
                id => d.0 == id,
            })
            .collect();
        if chosen.is_empty() {
            // BadDevice.
            return Err(Error(XINPUT_ERROR, wanted.into()));
        }
        let mut r = vec![0; 24];
        r[..2].copy_from_slice(&(chosen.len() as u16).to_le_bytes());
        for &&(id, role, attachment, name) in &chosen {
            let pointer = role == 1 || role == 3;
            let classes: u16 = if pointer { 7 } else { 1 };
            for v in [id, role, attachment, classes, name.len() as u16] {
                r.extend(v.to_le_bytes());
            }
            r.extend([1, 0]);
            r.extend(name.as_bytes());
            r.resize(r.len().next_multiple_of(4), 0);
            let source = id.to_le_bytes();
            let mut class = |kind: u16, data: Vec<u8>| {
                r.extend(kind.to_le_bytes());
                r.extend(((data.len() + 6) as u16 / 4).to_le_bytes());
                r.extend(source);
                r.extend(data);
            };
            if pointer {
                let mut buttons = (labels.len() as u16).to_le_bytes().to_vec();
                // The state of the buttons, and their names.
                buttons.extend([0; 4]);
                buttons.extend(labels.iter().flat_map(|l| l.to_le_bytes()));
                class(1, buttons);
                for (number, label) in axes.iter().enumerate() {
                    let mut axis = (number as u16).to_le_bytes().to_vec();
                    axis.extend(label.to_le_bytes());
                    // Minimum, maximum and value in 32.32, resolution, relative mode.
                    axis.extend((-1i32).to_le_bytes());
                    axis.extend([0; 4]);
                    axis.extend((-1i32).to_le_bytes());
                    axis.extend([0; 4]);
                    axis.extend(scrolled[number]);
                    axis.extend([0; 8]);
                    class(2, axis);
                }
                // Axis 2 scrolls up and down, axis 3 sideways, one unit a notch.
                for (number, kind) in [(2u16, 1u16), (3, 2)] {
                    let mut scroll = number.to_le_bytes().to_vec();
                    scroll.extend(kind.to_le_bytes());
                    scroll.extend([0; 6]);
                    scroll.extend(1i32.to_le_bytes());
                    scroll.extend([0; 4]);
                    class(3, scroll);
                }
            } else {
                let mut keys = 248u16.to_le_bytes().to_vec();
                keys.extend((8u32..256).flat_map(|k| k.to_le_bytes()));
                class(0, keys);
            }
        }
        self.reply_bytes(i, 48, &r);
        Ok(())
    }
}
