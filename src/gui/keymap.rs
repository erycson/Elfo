//! The XKB keymap of the Windows keyboard layout in use, so that Linux programs type what the
//! keys say. Codes are evdev's (XKB keycode = evdev + 8).

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW, ToUnicodeEx, VK_CONTROL, VK_MENU,
    VK_SHIFT,
};

/// Keys with a fixed name: (evdev code, keysym's name, keysym).
const NAMED: &[(u32, &str, u32)] = &[
    (1, "Escape", 0xff1b),
    (14, "BackSpace", 0xff08),
    (15, "Tab", 0xff09),
    (28, "Return", 0xff0d),
    (29, "Control_L", 0xffe3),
    (42, "Shift_L", 0xffe1),
    (54, "Shift_R", 0xffe2),
    (55, "KP_Multiply", 0xffaa),
    (56, "Alt_L", 0xffe9),
    (57, "space", 0x0020),
    (58, "Caps_Lock", 0xffe5),
    (59, "F1", 0xffbe),
    (60, "F2", 0xffbf),
    (61, "F3", 0xffc0),
    (62, "F4", 0xffc1),
    (63, "F5", 0xffc2),
    (64, "F6", 0xffc3),
    (65, "F7", 0xffc4),
    (66, "F8", 0xffc5),
    (67, "F9", 0xffc6),
    (68, "F10", 0xffc7),
    (69, "Num_Lock", 0xff7f),
    (70, "Scroll_Lock", 0xff14),
    (71, "KP_7", 0xffb7),
    (72, "KP_8", 0xffb8),
    (73, "KP_9", 0xffb9),
    (74, "KP_Subtract", 0xffad),
    (75, "KP_4", 0xffb4),
    (76, "KP_5", 0xffb5),
    (77, "KP_6", 0xffb6),
    (78, "KP_Add", 0xffab),
    (79, "KP_1", 0xffb1),
    (80, "KP_2", 0xffb2),
    (81, "KP_3", 0xffb3),
    (82, "KP_0", 0xffb0),
    (83, "KP_Decimal", 0xffae),
    (87, "F11", 0xffc8),
    (88, "F12", 0xffc9),
    (96, "KP_Enter", 0xff8d),
    (97, "Control_R", 0xffe4),
    (98, "KP_Divide", 0xffaf),
    (99, "Print", 0xff61),
    (102, "Home", 0xff50),
    (103, "Up", 0xff52),
    (104, "Prior", 0xff55),
    (105, "Left", 0xff51),
    (106, "Right", 0xff53),
    (107, "End", 0xff57),
    (108, "Down", 0xff54),
    (109, "Next", 0xff56),
    (110, "Insert", 0xff63),
    (111, "Delete", 0xffff),
    (119, "Pause", 0xff13),
    (125, "Super_L", 0xffeb),
    (126, "Super_R", 0xffec),
    (127, "Menu", 0xff67),
];

/// Scancodes (set 1, not extended) of the keys that type characters.
const TYPING: &[std::ops::RangeInclusive<u32>] = &[2..=13, 16..=27, 30..=41, 43..=53, 86..=86];
/// The two extra keys of the Brazilian and Japanese layouts.
const EXTRA: &[(u32, u32)] = &[(89, 0x73), (121, 0x7e)];

fn dead(c: u16) -> Option<&'static str> {
    Some(match c {
        0x00b4 | 0x0027 => "dead_acute",
        0x0060 => "dead_grave",
        0x007e => "dead_tilde",
        0x005e => "dead_circumflex",
        0x00a8 | 0x0022 => "dead_diaeresis",
        _ => return None,
    })
}

/// The keysym a scancode types with the given modifiers, on the current layout.
fn typed(scan: u32, shift: bool, altgr: bool) -> Option<String> {
    let mut state = [0u8; 256];
    if shift {
        state[usize::from(VK_SHIFT)] = 0x80;
    }
    if altgr {
        state[usize::from(VK_CONTROL)] = 0x80;
        state[usize::from(VK_MENU)] = 0x80;
    }
    let mut buffer = [0u16; 8];
    // SAFETY: the calls only read the state and write the buffer of the stated size. Flag 4
    // leaves the keyboard's own dead-key state alone.
    let n = unsafe {
        let layout = GetKeyboardLayout(0);
        let vk = MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK_EX, layout);
        if vk == 0 {
            return None;
        }
        ToUnicodeEx(vk, scan, state.as_ptr(), buffer.as_mut_ptr(), 8, 4, layout)
    };
    if n < 0 {
        return Some(dead(buffer[0]).map_or_else(|| format!("U{:04X}", buffer[0]), str::to_string));
    }
    (n == 1 && buffer[0] >= 0x20).then(|| format!("U{:04X}", buffer[0]))
}

/// The codes of the X keyboard mapping: evdev codes below this have keysyms.
pub const CODES: usize = 128;

/// The keysym of a name `typed` gives: `Uxxxx` or a dead key.
fn keysym(name: &str) -> u32 {
    match name {
        "dead_grave" => 0xfe50,
        "dead_acute" => 0xfe51,
        "dead_circumflex" => 0xfe52,
        "dead_tilde" => 0xfe53,
        "dead_diaeresis" => 0xfe57,
        _ => match u32::from_str_radix(name.trim_start_matches('U'), 16) {
            Ok(c) if c < 0x100 => c,
            Ok(c) => 0x0100_0000 | c,
            Err(_) => 0,
        },
    }
}

/// The keymap: XKB text for Wayland and the same keys as keysyms, four levels for each evdev
/// code, for X.
pub struct Keymap {
    pub text: String,
    /// The layout has a third level (AltGr).
    pub altgr: bool,
    pub keysyms: Vec<u32>,
}

pub fn build() -> Keymap {
    let mut keysyms = vec![0u32; CODES * 4];
    let mut codes = String::new();
    let mut symbols = String::new();
    let mut altgr = false;
    let mut add = |code: u32, class: &str, levels: &[String]| {
        codes.push_str(&format!("<K{code}>={};", code + 8));
        symbols.push_str(&format!(
            "key <K{code}> {{type=\"{class}\",[{}]}};\n",
            levels.join(",")
        ));
    };
    let typing = TYPING
        .iter()
        .flat_map(|r| r.clone())
        .map(|s| (s, s))
        .chain(EXTRA.iter().copied());
    for (code, scan) in typing {
        let Some(plain) = typed(scan, false, false) else {
            continue;
        };
        let shifted = typed(scan, true, false).unwrap_or_else(|| plain.clone());
        let third = typed(scan, false, true);
        let letter = u32::from_str_radix(plain.trim_start_matches('U'), 16)
            .ok()
            .and_then(char::from_u32)
            .is_some_and(char::is_alphabetic);
        let at = code as usize * 4;
        keysyms[at] = keysym(&plain);
        keysyms[at + 1] = keysym(&shifted);
        if let Some(third) = third {
            altgr = true;
            let fourth = typed(scan, true, true).unwrap_or_else(|| third.clone());
            let class = if letter {
                "FOUR_LEVEL_ALPHABETIC"
            } else {
                "FOUR_LEVEL"
            };
            keysyms[at + 2] = keysym(&third);
            keysyms[at + 3] = keysym(&fourth);
            add(code, class, &[plain, shifted, third, fourth]);
        } else {
            let class = if letter { "ALPHABETIC" } else { "TWO_LEVEL" };
            add(code, class, &[plain, shifted]);
        }
    }
    for &(code, name, sym) in NAMED {
        keysyms[code as usize * 4] = sym;
        add(code, "ONE_LEVEL", &[name.to_string()]);
    }
    // ISO_Level3_Shift for Wayland; Mode_switch, which the core protocol knows, for X.
    keysyms[400] = if altgr { 0xff7e } else { 0xffea };
    let right_alt = if altgr { "ISO_Level3_Shift" } else { "Alt_R" };
    add(100, "ONE_LEVEL", &[right_alt.to_string()]);
    let third = if altgr {
        "modifier_map Mod5 {<K100>};"
    } else {
        "modifier_map Mod1 {<K100>};"
    };
    let text = format!(
        r#"xkb_keymap {{
xkb_keycodes "elfo" {{ minimum=8; maximum=255; {codes} }};
xkb_types "elfo" {{
type "ONE_LEVEL" {{ modifiers=none; level_name[Level1]="Any"; }};
type "TWO_LEVEL" {{ modifiers=Shift; map[Shift]=Level2; level_name[Level1]="Base"; level_name[Level2]="Shift"; }};
type "ALPHABETIC" {{ modifiers=Shift+Lock; map[Shift]=Level2; map[Lock]=Level2; level_name[Level1]="Base"; level_name[Level2]="Caps"; }};
type "FOUR_LEVEL" {{ modifiers=Shift+Mod5; map[Shift]=Level2; map[Mod5]=Level3; map[Shift+Mod5]=Level4; level_name[Level1]="Base"; level_name[Level2]="Shift"; level_name[Level3]="AltGr"; level_name[Level4]="Shift AltGr"; }};
type "FOUR_LEVEL_ALPHABETIC" {{ modifiers=Shift+Lock+Mod5; map[Shift]=Level2; map[Lock]=Level2; map[Mod5]=Level3; map[Shift+Mod5]=Level4; map[Lock+Mod5]=Level3; map[Shift+Lock+Mod5]=Level4; level_name[Level1]="Base"; level_name[Level2]="Caps"; level_name[Level3]="AltGr"; level_name[Level4]="Shift AltGr"; }};
}};
xkb_compatibility "elfo" {{
interpret Shift_L+AnyOf(all) {{ action=SetMods(modifiers=Shift); }};
interpret Shift_R+AnyOf(all) {{ action=SetMods(modifiers=Shift); }};
interpret Control_L+AnyOf(all) {{ action=SetMods(modifiers=Control); }};
interpret Control_R+AnyOf(all) {{ action=SetMods(modifiers=Control); }};
interpret Alt_L+AnyOf(all) {{ action=SetMods(modifiers=Mod1); }};
interpret Super_L+AnyOf(all) {{ action=SetMods(modifiers=Mod4); }};
interpret Caps_Lock+AnyOf(all) {{ action=LockMods(modifiers=Lock); }};
interpret ISO_Level3_Shift+AnyOf(all) {{ action=SetMods(modifiers=Mod5); }};
}};
xkb_symbols "elfo" {{
{symbols}modifier_map Shift {{<K42>,<K54>}};
modifier_map Lock {{<K58>}};
modifier_map Control {{<K29>,<K97>}};
modifier_map Mod1 {{<K56>}};
modifier_map Mod4 {{<K125>,<K126>}};
{third}
}};
}};
"#
    );
    Keymap {
        text,
        altgr,
        keysyms,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keymap_names_every_key_it_uses() {
        let map = super::build();
        let text = map.text;
        assert_eq!(map.keysyms[30 * 4 + 1], map.keysyms[30 * 4] - 0x20);
        assert!(text.contains("<K30>=38;"));
        for line in text.lines().filter(|l| l.starts_with("key <")) {
            let name = &line[4..line.find('{').unwrap() - 1];
            assert!(text.contains(&format!("{name}=")), "{name}");
        }
    }
}
