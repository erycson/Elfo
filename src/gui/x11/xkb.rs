//! XKEYBOARD: the parts Xlib, xkbcommon-x11 (Qt) and GTK read to build their keymap, and the
//! notice of modifiers changing that keeps their state. The keys are those of the core mapping:
//! the layout of Windows, one group, up to four levels.

use super::*;

pub const XKB: u8 = 131;
pub const XKB_EVENT: u8 = 85;
pub const XKB_ERROR: u8 = 145;
/// The id of the core keyboard, as XInput numbers the devices.
const DEVICE: u8 = 3;
const MIN_KEY: u8 = 8;
const MAX_KEY: u8 = 255;
const KEYS: u8 = MAX_KEY - MIN_KEY + 1;

const SHIFT: u8 = 1;
const LOCK: u8 = 2;
const MOD5: u8 = 128;

/// The key types: their names, modifiers, and the level each combination gives (from 0).
type Type = (&'static str, u8, u8, &'static [(u8, u8)]);
const TYPES: [Type; 6] = [
    ("ONE_LEVEL", 0, 1, &[]),
    ("TWO_LEVEL", SHIFT, 2, &[(SHIFT, 1)]),
    ("ALPHABETIC", SHIFT | LOCK, 2, &[(SHIFT, 1), (LOCK, 1)]),
    ("KEYPAD", SHIFT, 2, &[(SHIFT, 1)]),
    (
        "FOUR_LEVEL",
        SHIFT | MOD5,
        4,
        &[(SHIFT, 1), (MOD5, 2), (SHIFT | MOD5, 3)],
    ),
    (
        "FOUR_LEVEL_ALPHABETIC",
        SHIFT | LOCK | MOD5,
        4,
        &[
            (SHIFT, 1),
            (LOCK, 1),
            (MOD5, 2),
            (SHIFT | MOD5, 3),
            (LOCK | MOD5, 2),
            (SHIFT | LOCK | MOD5, 3),
        ],
    ),
];

const fn word(a: u8, b: u8) -> [u8; 2] {
    u16::from_le_bytes([a, b]).to_le_bytes()
}

fn pad(data: &mut Vec<u8>) {
    data.resize(data.len().next_multiple_of(4), 0);
}

/// Whether the two keysyms are the small and capital forms of a letter.
fn letter(small: u32, capital: u32) -> bool {
    let code = if small >= 0x0100_0000 {
        small - 0x0100_0000
    } else {
        small
    };
    small != capital && char::from_u32(code).is_some_and(char::is_alphabetic)
}

impl X11 {
    pub(super) fn xkb(&mut self, i: usize, minor: u8, body: &[u8]) -> Result {
        let half = |at: usize| {
            body.get(at..at + 2)
                .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
        };
        let whole = |at: usize| u32::from(half(at)) | u32::from(half(at + 2)) << 16;
        match minor {
            // UseExtension: version 1.0.
            0 => self.reply_bytes(i, 1, &[1, 0, 0, 0]),
            // SelectEvents: only the state notice is sent. Which it clears, which it selects whole.
            1 => {
                const STATE: u16 = 1 << 2;
                let (affect, clear) = (half(2), half(4));
                if affect & STATE != 0 {
                    self.input.state_notice.retain(|&c| c != i);
                    if clear & STATE == 0 {
                        self.input.state_notice.push(i);
                    }
                }
            }
            // Bell, LatchLockState, SetControls, SetMap, SetCompatMap, SetIndicatorMap, SetNames.
            3 | 5 | 7 | 9 | 11 | 14 | 18 => {}
            4 => self.xkb_state(i),
            6 => self.xkb_controls(i),
            // GetMap: the parts asked for in full or in part, always whole.
            8 => self.xkb_map(i, half(2) | half(4)),
            // GetCompatMap, GetIndicatorState, GetIndicatorMap, GetNamedIndicator: none.
            10 | 12 | 13 => self.reply_bytes(i, DEVICE, &[0; 24]),
            15 => {
                let mut r = vec![0; 24];
                r[..4].copy_from_slice(&whole(8).to_le_bytes());
                self.reply_bytes(i, DEVICE, &r);
            }
            17 => self.xkb_names(i, whole(4)),
            // PerClientFlags: none is supported. A repeat stays a release and a press.
            21 => self.reply_bytes(i, DEVICE, &[0; 24]),
            // ListComponents: nothing to list.
            22 => self.reply_bytes(i, DEVICE, &[0; 24]),
            // GetDeviceInfo: the id of the core keyboard is what is asked.
            24 => self.reply_bytes(i, DEVICE, &[0; 28]),
            _ => return Err(Error(IMPLEMENTATION, 0)),
        }
        Ok(())
    }

    /// The keysyms of a keycode and its type, with as many levels as the type.
    fn xkb_key(&self, keycode: u8) -> (u8, Vec<u32>) {
        let row = self.keyboard_mapping(keycode, 1);
        let [a, mut b, c, d] = [row[0], row[1], row[2], row[3]];
        // The core mapping names AltGr Mode_switch, for those without XKB.
        let a = if a == 0xff7e { 0xfe03 } else { a };
        if b == 0 {
            b = a;
        }
        if c != 0 || d != 0 {
            (if letter(a, b) { 5 } else { 4 }, vec![a, b, c, d])
        } else if b != a {
            (if letter(a, b) { 2 } else { 1 }, vec![a, b])
        } else if a != 0 {
            (0, vec![a])
        } else {
            (0, Vec::new())
        }
    }

    fn xkb_map(&mut self, i: usize, asked: u16) {
        const TYPES_PART: u16 = 1;
        const SYMS: u16 = 2;
        const MODMAP: u16 = 4;
        const EXPLICIT: u16 = 8;
        const ACTIONS: u16 = 16;
        const VMODS: u16 = 64;
        const VMODMAP: u16 = 128;
        let present = asked & (TYPES_PART | SYMS | MODMAP | EXPLICIT | ACTIONS | VMODS | VMODMAP);
        let keys: Vec<(u8, Vec<u32>)> = (MIN_KEY..=MAX_KEY).map(|k| self.xkb_key(k)).collect();
        let modifiers: Vec<(u8, u8)> = self
            .modifier_mapping()
            .chunks(2)
            .enumerate()
            .flat_map(|(bit, pair)| pair.iter().map(move |&key| (key, 1u8 << bit)))
            .filter(|&(key, _)| key != 0)
            .collect();

        let mut r = vec![0u8; 32];
        r[2] = MIN_KEY;
        r[3] = MAX_KEY;
        r[4..6].copy_from_slice(&present.to_le_bytes());
        // A part that is there covers every key, and one that is not says nothing.
        let range = |part: u16| {
            if present & part != 0 {
                (MIN_KEY, KEYS)
            } else {
                (0, 0)
            }
        };
        if present & TYPES_PART != 0 {
            (r[7], r[8]) = (TYPES.len() as u8, TYPES.len() as u8);
        }
        (r[9], r[12]) = range(SYMS);
        if present & SYMS != 0 {
            let total: usize = keys.iter().map(|k| k.1.len()).sum();
            r[10..12].copy_from_slice(&(total as u16).to_le_bytes());
        }
        (r[13], r[16]) = range(ACTIONS);
        (r[20], r[21]) = range(EXPLICIT);
        (r[23], r[24]) = range(MODMAP);
        if present & MODMAP != 0 {
            r[25] = modifiers.len() as u8;
        }
        (r[26], r[27]) = range(VMODMAP);

        if present & TYPES_PART != 0 {
            for (_, mods, levels, map) in TYPES {
                r.extend([mods, mods, 0, 0, levels, map.len() as u8, 0, 0]);
                for &(m, level) in map {
                    r.extend([1, m, level, m, 0, 0, 0, 0]);
                }
            }
        }
        if present & SYMS != 0 {
            for (kind, syms) in &keys {
                let width = syms.len() as u8;
                r.extend([*kind, 0, 0, 0, u8::from(width != 0), width]);
                r.extend(word(width, 0));
                for s in syms {
                    r.extend(s.to_le_bytes());
                }
            }
        }
        if present & ACTIONS != 0 {
            // No key has actions: the state comes from the server.
            r.resize(r.len() + usize::from(KEYS), 0);
            pad(&mut r);
        }
        if present & MODMAP != 0 {
            for (key, mods) in modifiers {
                r.extend([key, mods]);
            }
            pad(&mut r);
        }
        self.reply_bytes(i, DEVICE, &r);
    }

    fn xkb_names(&mut self, i: usize, asked: u32) {
        // Keycodes, symbols, types, compat, type and level names, indicators, key names and
        // aliases, virtual modifiers and groups; no geometry.
        let which = asked & 0x1ff5;
        let atoms = |x: &mut X11, names: &[&str]| -> Vec<u8> {
            names
                .iter()
                .flat_map(|n| x.intern(n).to_le_bytes())
                .collect()
        };
        let mut r = vec![0u8; 24];
        r[0..4].copy_from_slice(&which.to_le_bytes());
        (r[4], r[5]) = (MIN_KEY, MAX_KEY);
        r[6] = TYPES.len() as u8;
        // One group.
        r[7] = u8::from(which & 4096 != 0);
        (r[10], r[11]) = if which & 512 != 0 {
            (MIN_KEY, KEYS)
        } else {
            (0, 0)
        };
        if which & 128 != 0 {
            let levels: u16 = TYPES.iter().map(|t| u16::from(t.2)).sum();
            r[18..20].copy_from_slice(&levels.to_le_bytes());
        }
        for (bit, name) in [(1, "evdev"), (4, "pc"), (16, "complete"), (32, "complete")] {
            if which & bit != 0 {
                r.extend(atoms(self, &[name]));
            }
        }
        if which & 64 != 0 {
            r.extend(atoms(self, &TYPES.map(|t| t.0)));
        }
        if which & 128 != 0 {
            r.extend(TYPES.map(|t| t.2));
            pad(&mut r);
            for (_, _, levels, _) in TYPES {
                let names = ["Level1", "Level2", "Level3", "Level4"];
                r.extend(atoms(self, &names[..usize::from(levels)]));
            }
        }
        if which & 4096 != 0 {
            r.extend(atoms(self, &["Elfo"]));
        }
        if which & 512 != 0 {
            for key in MIN_KEY..=MAX_KEY {
                let mut name = [0u8; 4];
                for (to, from) in name
                    .iter_mut()
                    .zip(format!("K{}", key - MIN_KEY).into_bytes())
                {
                    *to = from;
                }
                r.extend(name);
            }
        }
        self.reply_bytes(i, DEVICE, &r);
    }

    fn xkb_controls(&mut self, i: usize) {
        let mut r = vec![0u8; 84];
        // One group.
        r[1] = 1;
        // Repeat delay and interval, in ms.
        r[12..14].copy_from_slice(&500u16.to_le_bytes());
        r[14..16].copy_from_slice(&30u16.to_le_bytes());
        // RepeatKeys, and every key repeats.
        r[48..52].copy_from_slice(&1u32.to_le_bytes());
        r[52..84].fill(0xff);
        self.reply_bytes(i, DEVICE, &r);
    }

    /// Modifiers, the base ones, the locked ones and the buttons, as XKB tells a state.
    fn xkb_modifiers(&self) -> (u8, u8, u8, u16) {
        let (held, locked, buttons) = self.input.modifiers();
        ((held | locked) as u8, held as u8, locked as u8, buttons)
    }

    fn xkb_state(&mut self, i: usize) {
        let (mods, base, locked, buttons) = self.xkb_modifiers();
        let mut r = vec![0u8; 24];
        r[0..4].copy_from_slice(&[mods, base, 0, locked]);
        r[10..15].copy_from_slice(&[mods, mods, mods, mods, mods]);
        r[16..18].copy_from_slice(&buttons.to_le_bytes());
        self.reply_bytes(i, DEVICE, &r);
    }

    /// Tells those who asked that the modifiers changed.
    pub(super) fn xkb_state_changed(&mut self) {
        let (mods, base, locked, buttons) = self.xkb_modifiers();
        let mut e = [0u8; 32];
        e[0] = XKB_EVENT;
        // StateNotify.
        e[1] = 2;
        e[4..8].copy_from_slice(&self.now().to_le_bytes());
        e[8..13].copy_from_slice(&[DEVICE, mods, base, 0, locked]);
        e[19..24].copy_from_slice(&[mods, mods, mods, mods, mods]);
        e[24..26].copy_from_slice(&buttons.to_le_bytes());
        // Modifier state, base and lock changed, and what follows from them.
        e[26..28].copy_from_slice(&0x1f0bu16.to_le_bytes());
        for i in self.input.state_notice.clone() {
            self.event(i, e);
        }
    }
}
