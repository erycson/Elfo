//! The XKB keymap of the Windows keyboard layout in use, so that Linux programs type what the
//! keys say. Codes are evdev's (XKB keycode = evdev + 8).

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW, ToUnicodeEx, VK_CONTROL, VK_MENU,
    VK_SHIFT,
};

/// Keys with a fixed name: (evdev code, keysym).
const NAMED: &[(u32, &str)] = &[
    (1, "Escape"),
    (14, "BackSpace"),
    (15, "Tab"),
    (28, "Return"),
    (29, "Control_L"),
    (42, "Shift_L"),
    (54, "Shift_R"),
    (55, "KP_Multiply"),
    (56, "Alt_L"),
    (57, "space"),
    (58, "Caps_Lock"),
    (59, "F1"),
    (60, "F2"),
    (61, "F3"),
    (62, "F4"),
    (63, "F5"),
    (64, "F6"),
    (65, "F7"),
    (66, "F8"),
    (67, "F9"),
    (68, "F10"),
    (69, "Num_Lock"),
    (70, "Scroll_Lock"),
    (71, "KP_7"),
    (72, "KP_8"),
    (73, "KP_9"),
    (74, "KP_Subtract"),
    (75, "KP_4"),
    (76, "KP_5"),
    (77, "KP_6"),
    (78, "KP_Add"),
    (79, "KP_1"),
    (80, "KP_2"),
    (81, "KP_3"),
    (82, "KP_0"),
    (83, "KP_Decimal"),
    (87, "F11"),
    (88, "F12"),
    (96, "KP_Enter"),
    (97, "Control_R"),
    (98, "KP_Divide"),
    (99, "Print"),
    (102, "Home"),
    (103, "Up"),
    (104, "Prior"),
    (105, "Left"),
    (106, "Right"),
    (107, "End"),
    (108, "Down"),
    (109, "Next"),
    (110, "Insert"),
    (111, "Delete"),
    (119, "Pause"),
    (125, "Super_L"),
    (126, "Super_R"),
    (127, "Menu"),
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

/// The keymap text and whether the layout has a third level (AltGr).
pub fn build() -> (String, bool) {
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
        if let Some(third) = third {
            altgr = true;
            let fourth = typed(scan, true, true).unwrap_or_else(|| third.clone());
            let class = if letter {
                "FOUR_LEVEL_ALPHABETIC"
            } else {
                "FOUR_LEVEL"
            };
            add(code, class, &[plain, shifted, third, fourth]);
        } else {
            let class = if letter { "ALPHABETIC" } else { "TWO_LEVEL" };
            add(code, class, &[plain, shifted]);
        }
    }
    for &(code, name) in NAMED {
        add(code, "ONE_LEVEL", &[name.to_string()]);
    }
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
    (text, altgr)
}

#[cfg(test)]
mod tests {
    #[test]
    fn keymap_names_every_key_it_uses() {
        let (text, _) = super::build();
        assert!(text.contains("<K30>=38;"));
        for line in text.lines().filter(|l| l.starts_with("key <")) {
            let name = &line[4..line.find('{').unwrap() - 1];
            assert!(text.contains(&format!("{name}=")), "{name}");
        }
    }
}
