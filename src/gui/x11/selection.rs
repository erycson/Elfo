//! Atoms, selections, colour names, and the bridge between the `CLIPBOARD` selection and the
//! clipboard of Windows: the server takes the text and the image of a program that claims the
//! selection, and owns it itself while they come from Windows.

use super::xfixes::{OWNER_CLOSED, OWNER_DESTROYED, SET_OWNER};
use super::*;

/// The atoms every server has, in their fixed order from 1.
pub const PREDEFINED: [&str; 68] = [
    "PRIMARY",
    "SECONDARY",
    "ARC",
    "ATOM",
    "BITMAP",
    "CARDINAL",
    "COLORMAP",
    "CURSOR",
    "CUT_BUFFER0",
    "CUT_BUFFER1",
    "CUT_BUFFER2",
    "CUT_BUFFER3",
    "CUT_BUFFER4",
    "CUT_BUFFER5",
    "CUT_BUFFER6",
    "CUT_BUFFER7",
    "DRAWABLE",
    "FONT",
    "INTEGER",
    "PIXMAP",
    "POINT",
    "RECTANGLE",
    "RESOURCE_MANAGER",
    "RGB_COLOR_MAP",
    "RGB_BEST_MAP",
    "RGB_BLUE_MAP",
    "RGB_DEFAULT_MAP",
    "RGB_GRAY_MAP",
    "RGB_GREEN_MAP",
    "RGB_RED_MAP",
    "STRING",
    "VISUALID",
    "WINDOW",
    "WM_COMMAND",
    "WM_HINTS",
    "WM_CLIENT_MACHINE",
    "WM_ICON_NAME",
    "WM_ICON_SIZE",
    "WM_NAME",
    "WM_NORMAL_HINTS",
    "WM_SIZE_HINTS",
    "WM_ZOOM_HINTS",
    "MIN_SPACE",
    "NORM_SPACE",
    "MAX_SPACE",
    "END_SPACE",
    "SUPERSCRIPT_X",
    "SUPERSCRIPT_Y",
    "SUBSCRIPT_X",
    "SUBSCRIPT_Y",
    "UNDERLINE_POSITION",
    "UNDERLINE_THICKNESS",
    "STRIKEOUT_ASCENT",
    "STRIKEOUT_DESCENT",
    "ITALIC_ANGLE",
    "X_HEIGHT",
    "QUAD_WIDTH",
    "WEIGHT",
    "POINT_SIZE",
    "RESOLUTION",
    "COPYRIGHT",
    "NOTICE",
    "FONT_NAME",
    "FAMILY_NAME",
    "FULL_NAME",
    "CAP_HEIGHT",
    "WM_CLASS",
    "WM_TRANSIENT_FOR",
];

/// The names of the target of an image, the only kind that goes through.
const IMAGE_TARGET: &str = "image/png";

/// The property of the server's window that receives a program's data.
const TEXT_PROPERTY: &str = "_ELFO_CLIPBOARD";

/// The names of the targets that are the text of the clipboard.
const TEXT_TARGETS: [&str; 4] = [
    "UTF8_STRING",
    "TEXT",
    "text/plain;charset=utf-8",
    "text/plain",
];

#[derive(Clone, Copy)]
struct Owner {
    client: usize,
    window: u32,
    time: u32,
}

/// What is asked of the owner of the clipboard, one target after the other.
struct Taking {
    owner: Owner,
    /// The target being asked: `TARGETS`, a text one or the image one.
    target: u32,
    /// Those to ask after it.
    next: Vec<u32>,
    /// The parts of data coming in increments.
    parts: Option<Vec<u8>>,
    /// The selection asked: the clipboard, or that of a drag.
    selection: u32,
    purpose: Purpose,
    text: Vec<u8>,
    png: Vec<u8>,
}

/// What the data is for.
#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    Clipboard,
    /// A drag that left the windows.
    Outside,
    /// The request `u32` of the Wayland target of a drag.
    Wayland(u32),
}

#[derive(Default)]
pub struct State {
    owners: HashMap<u32, Owner>,
    /// What the clipboard of Windows holds: `CLIP_TEXT` and `CLIP_IMAGE`.
    pub windows: u32,
    /// The data being taken from the owner of the clipboard.
    taking: Option<Taking>,
    /// Requests of a Wayland target waiting for the one above.
    wanted: Vec<(u32, String)>,
    /// A program's data went to the clipboard of Windows.
    copied: bool,
}

impl X11 {
    pub(super) fn intern(&mut self, name: &str) -> u32 {
        if let Some(&atom) = self.atom_ids.get(name) {
            return atom;
        }
        self.atoms.push(name.to_string());
        let atom = self.atoms.len() as u32;
        self.atom_ids.insert(name.to_string(), atom);
        atom
    }

    pub(super) fn atom_name(&self, atom: u32) -> Option<&str> {
        let at = (atom as usize).checked_sub(1)?;
        self.atoms.get(at).map(String::as_str)
    }

    pub(super) fn selection_owner(&mut self, selection: u32) -> u32 {
        match self.selection.owners.get(&selection) {
            Some(o) => o.window,
            None if self.selection.windows != 0
                && self.atom_name(selection) == Some("CLIPBOARD") =>
            {
                CLIP_WINDOW
            }
            None if self.dnd.drag.is_some()
                && self.atom_name(selection) == Some("XdndSelection") =>
            {
                CLIP_WINDOW
            }
            None => 0,
        }
    }

    pub(super) fn set_selection_owner(
        &mut self,
        client: usize,
        selection: u32,
        window: u32,
        time: u32,
    ) -> Result {
        if self.atom_name(selection).is_none() {
            return Err(Error(ATOM, selection));
        }
        if window != 0 {
            self.need_window(window)?;
        }
        let time = if time == 0 { self.now() } else { time };
        if let Some(&old) = self.selection.owners.get(&selection) {
            // A request made before the current owner took it changes nothing.
            if (time.wrapping_sub(old.time) as i32) < 0 {
                return Ok(());
            }
            if window == 0 || old.client != client {
                self.selection_clear(old, selection, time);
            }
        }
        if window == 0 {
            self.selection.owners.remove(&selection);
            self.selection_changed(selection, 0, time, SET_OWNER);
            return Ok(());
        }
        self.selection.owners.insert(
            selection,
            Owner {
                client,
                window,
                time,
            },
        );
        self.selection_changed(selection, window, time, SET_OWNER);
        // A drag of a program begins: the window under the pointer is reported while it lasts.
        if self.atom_name(selection) == Some("XdndSelection") && self.dnd.drag.is_none() {
            self.dnd.source = true;
            // The window it drags from may still wait for its first frame.
            self.present_now();
            server::request(crate::gui::DRAG, &[1], &[]);
        }
        if self.atom_name(selection) == Some("CLIPBOARD") {
            // Ask for the data now: the program may be gone when Windows wants it.
            let targets = self.intern("TARGETS");
            let owner = Owner {
                client,
                window,
                time,
            };
            self.start_taking(owner, selection, targets, Purpose::Clipboard);
        }
        Ok(())
    }

    fn selection_clear(&mut self, old: Owner, selection: u32, time: u32) {
        let event = xproto::SelectionClearEvent {
            response_type: xproto::SELECTION_CLEAR_EVENT,
            sequence: 0,
            time,
            owner: old.window,
            selection,
        };
        self.event(old.client, event.into());
    }

    #[allow(clippy::too_many_arguments)]
    fn ask_owner(
        &mut self,
        client: usize,
        owner: u32,
        requestor: u32,
        selection: u32,
        target: u32,
        property: u32,
        time: u32,
    ) {
        let event = xproto::SelectionRequestEvent {
            response_type: xproto::SELECTION_REQUEST_EVENT,
            sequence: 0,
            time,
            owner,
            requestor,
            selection,
            target,
            property,
        };
        self.event(client, event.into());
    }

    pub(super) fn convert_selection(
        &mut self,
        client: usize,
        requestor: u32,
        selection: u32,
        target: u32,
        property: u32,
        time: u32,
    ) {
        // What Windows dropped, or Wayland drags, has the server as its source.
        let dropped = self.atom_name(selection) == Some("XdndSelection")
            && self.dnd.drag.as_ref().is_some_and(|d| d.client == client);
        if !dropped && let Some(&o) = self.selection.owners.get(&selection) {
            self.ask_owner(
                o.client, o.window, requestor, selection, target, property, time,
            );
            return;
        }
        let mut answered = 0;
        if dropped {
            let (given, later) = self.give_drop(requestor, selection, target, property, time);
            if later {
                return;
            }
            if given {
                answered = property;
            }
        }
        if self.atom_name(selection) == Some("CLIPBOARD") && self.selection.windows != 0 {
            // Old programs give no property: the target names it.
            let property = if property == 0 { target } else { property };
            if self.give_windows(requestor, target, property) {
                answered = property;
            }
        }
        self.selection_notify(client, requestor, selection, target, answered, time);
    }

    pub(super) fn selection_notify(
        &mut self,
        client: usize,
        requestor: u32,
        selection: u32,
        target: u32,
        property: u32,
        time: u32,
    ) {
        let event = xproto::SelectionNotifyEvent {
            response_type: xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time,
            requestor,
            selection,
            target,
            property,
        };
        self.event(client, event.into());
    }

    fn give_windows(&mut self, requestor: u32, target: u32, property: u32) -> bool {
        let Some(name) = self.atom_name(target).map(str::to_string) else {
            return false;
        };
        let kinds = self.selection.windows;
        if name == "TARGETS" {
            let mut targets = vec!["TARGETS"];
            if kinds & CLIP_TEXT != 0 {
                targets.push("STRING");
                targets.extend(TEXT_TARGETS);
            }
            if kinds & CLIP_IMAGE != 0 {
                targets.push(IMAGE_TARGET);
            }
            let data: Vec<u8> = targets
                .iter()
                .flat_map(|n| self.intern(n).to_le_bytes())
                .collect();
            let kind = self.intern("ATOM");
            return self
                .change_property(requestor, property, kind, 32, 0, &data)
                .is_ok();
        }
        let latin = name == "STRING";
        let image = name == IMAGE_TARGET;
        let wanted = if image { CLIP_IMAGE } else { CLIP_TEXT };
        if kinds & wanted == 0 || !(image || latin || TEXT_TARGETS.contains(&name.as_str())) {
            return false;
        }
        let Some(data) = server::request(CLIPBOARD_GET, &[u32::from(image)], &[]) else {
            return false;
        };
        let (kind, data) = if latin {
            let data = String::from_utf8_lossy(&data)
                .chars()
                .map(|c| u8::try_from(c).unwrap_or(b'?'))
                .collect();
            (target, data)
        } else if name == "TEXT" {
            (self.intern("UTF8_STRING"), data)
        } else {
            (target, data)
        };
        self.change_property(requestor, property, kind, 8, 0, &data)
            .is_ok()
    }

    /// Asks the owner of the clipboard for one of its targets.
    fn take_target(&mut self, target: u32) {
        let property = self.intern(TEXT_PROPERTY);
        let Some(taking) = self.selection.taking.as_mut() else {
            return;
        };
        let selection = taking.selection;
        taking.target = target;
        let o = taking.owner;
        self.ask_owner(
            o.client,
            o.window,
            CLIP_WINDOW,
            selection,
            target,
            property,
            o.time,
        );
    }

    /// A drag of a program left the windows: its data is asked for, to go on in Windows.
    pub fn drag_out(&mut self) {
        let selection = self.intern("XdndSelection");
        let Some(&owner) = self.selection.owners.get(&selection) else {
            return;
        };
        let target = self.intern(crate::gui::drag::URI_TYPE);
        self.start_taking(owner, selection, target, Purpose::Outside);
    }

    fn start_taking(&mut self, owner: Owner, selection: u32, target: u32, purpose: Purpose) {
        // A request that is cut short still gets an answer.
        if let Some(Purpose::Wayland(token)) = self.selection.taking.as_ref().map(|t| t.purpose) {
            self.dnd.out.push(dnd::Bridge::Data { token, data: None });
        }
        self.selection.taking = Some(Taking {
            owner,
            target,
            next: Vec::new(),
            parts: None,
            selection,
            purpose,
            text: Vec::new(),
            png: Vec::new(),
        });
        self.take_target(target);
    }

    /// The Wayland target of an X drag asks for a type: the source is asked for it.
    pub fn source_read(&mut self, token: u32, mime: String) {
        self.selection.wanted.push((token, mime));
        self.next_wanted();
    }

    fn next_wanted(&mut self) {
        while self.selection.taking.is_none() && !self.selection.wanted.is_empty() {
            let (token, mime) = self.selection.wanted.remove(0);
            let selection = self.intern("XdndSelection");
            let Some(&owner) = self.selection.owners.get(&selection) else {
                self.dnd.out.push(dnd::Bridge::Data { token, data: None });
                continue;
            };
            // Text of an X source is often only said as `UTF8_STRING`.
            let target = if mime.starts_with("text/plain") && !self.source_lists(&mime) {
                self.intern("UTF8_STRING")
            } else {
                self.intern(&mime)
            };
            self.start_taking(owner, selection, target, Purpose::Wayland(token));
        }
    }

    /// The owner of the clipboard answered the server's request: a `SelectionNotify`.
    pub(super) fn selection_arrived(&mut self, event: &[u8; 32]) {
        let property = u32::from_le_bytes([event[20], event[21], event[22], event[23]]);
        if self.selection.taking.is_none() {
            return;
        }
        let incremental = self.intern("INCR");
        let value = self
            .window_mut(CLIP_WINDOW)
            .and_then(|w| w.properties.get(&property))
            .map(|p| (p.kind, p.data.clone()));
        let Some((kind, data)) = value else {
            // Refused.
            self.took(None);
            return;
        };
        if kind == incremental {
            // Each part comes as the property again, after it is deleted.
            if let Some(taking) = self.selection.taking.as_mut() {
                taking.parts = Some(Vec::new());
            }
        } else {
            self.took(Some((kind, data)));
        }
        self.delete_property(CLIP_WINDOW, property);
    }

    /// The answer to the target being asked: asks the next, or gives Windows what there is.
    fn took(&mut self, value: Option<(u32, Vec<u8>)>) {
        let atoms = self.intern("ATOM");
        let targets = self.intern("TARGETS");
        let image = self.intern(IMAGE_TARGET);
        let utf8 = self.intern("UTF8_STRING");
        let texts: Vec<u32> = TEXT_TARGETS.iter().map(|n| self.intern(n)).collect();
        let Some(taking) = self.selection.taking.as_mut() else {
            return;
        };
        match taking.purpose {
            Purpose::Clipboard => {}
            Purpose::Outside => {
                match value {
                    Some((_, data)) => {
                        self.selection.taking = None;
                        crate::gui::drag::export(&data);
                    }
                    // No files: the text.
                    None if taking.target != utf8 => self.take_target(utf8),
                    None => self.selection.taking = None,
                }
                return;
            }
            Purpose::Wayland(token) => {
                self.selection.taking = None;
                let data = value.map(|v| v.1);
                self.dnd.out.push(dnd::Bridge::Data { token, data });
                self.next_wanted();
                return;
            }
        }
        if taking.target == targets {
            let offered: Vec<u32> = match &value {
                Some((kind, data)) if *kind == atoms => data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&a| u32::from_le_bytes(a))
                    .collect(),
                _ => Vec::new(),
            };
            let text = texts.iter().find(|t| offered.contains(t)).copied();
            taking.next = text.into_iter().collect();
            if offered.contains(&image) {
                taking.next.push(image);
            }
            // An owner that does not list what it has is asked for text.
            if taking.next.is_empty() {
                taking.next.push(utf8);
            }
        } else if let Some((_, data)) = value {
            if taking.target == image {
                taking.png = data;
            } else {
                taking.text = data;
            }
        }
        if !taking.next.is_empty() {
            let next = taking.next.remove(0);
            self.take_target(next);
        } else if let Some(taking) = self.selection.taking.take() {
            self.copy_to_windows(&taking.text, &taking.png);
        }
    }

    /// A property of the server's window changed: a part of incremental data.
    pub(super) fn clipboard_part(&mut self, property: u32) {
        let waiting = self
            .selection
            .taking
            .as_ref()
            .is_some_and(|t| t.parts.is_some());
        if !waiting || self.atom_name(property) != Some(TEXT_PROPERTY) {
            return;
        }
        let Some((kind, data)) = self
            .window(CLIP_WINDOW)
            .and_then(|w| w.properties.get(&property))
            .map(|p| (p.kind, p.data.clone()))
        else {
            return;
        };
        let Some(parts) = self
            .selection
            .taking
            .as_mut()
            .and_then(|t| t.parts.as_mut())
        else {
            return;
        };
        if data.is_empty() {
            // An empty part ends the data.
            let whole = std::mem::take(parts);
            if let Some(taking) = self.selection.taking.as_mut() {
                taking.parts = None;
            }
            self.took(Some((kind, whole)));
        } else if parts.len() + data.len() <= MAX_CLIPBOARD {
            parts.extend_from_slice(&data);
        } else {
            self.selection.taking = None;
        }
        self.delete_property(CLIP_WINDOW, property);
    }

    fn copy_to_windows(&mut self, text: &[u8], png: &[u8]) {
        let length = text.len() + png.len();
        // Refused when no window of the container has the focus.
        if length != 0
            && length <= MAX_CLIPBOARD
            && server::request(CLIPBOARD_SET, &[text.len() as u32], &[text, png].concat()).is_some()
        {
            self.selection.windows =
                u32::from(!text.is_empty()) * CLIP_TEXT + u32::from(!png.is_empty()) * CLIP_IMAGE;
            self.selection.copied = true;
        }
    }

    /// What the clipboard of Windows holds, as far as the X server knows.
    pub fn clipboard_kinds(&self) -> u32 {
        self.selection.windows
    }

    /// Whether a program copied text since the last call.
    pub fn take_copied(&mut self) -> bool {
        std::mem::take(&mut self.selection.copied)
    }

    /// Another program, of Windows or of Wayland, changed the clipboard.
    pub fn clipboard_changed(&mut self, kinds: u32) {
        self.selection.windows = kinds;
        let atom = self.intern("CLIPBOARD");
        let time = self.now();
        if let Some(old) = self.selection.owners.remove(&atom) {
            self.selection_clear(old, atom, time);
        }
        let owner = if kinds != 0 { CLIP_WINDOW } else { 0 };
        self.selection_changed(atom, owner, time, SET_OWNER);
    }

    pub(super) fn forget_window_selections(&mut self, window: u32) {
        self.lose_selections(OWNER_DESTROYED, |o| o.window == window);
    }

    pub(super) fn forget_client_selections(&mut self, client: usize) {
        self.lose_selections(OWNER_CLOSED, |o| o.client == client);
    }

    fn lose_selections(&mut self, why: u8, gone: impl Fn(&Owner) -> bool) {
        let lost: Vec<u32> = self
            .selection
            .owners
            .iter()
            .filter(|o| gone(o.1))
            .map(|o| *o.0)
            .collect();
        for selection in lost {
            if self.atom_name(selection) == Some("XdndSelection") {
                self.source_gone();
            }
            if let Some(old) = self.selection.owners.remove(&selection) {
                self.selection_changed(selection, 0, old.time, why);
            }
        }
    }
}

/// The pixel of a colour: a name of the X colour database, or a numeric specification.
pub(super) fn color(name: &[u8]) -> Option<u32> {
    let name: String = String::from_utf8_lossy(name)
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    // The leading 8 bits of a hexadecimal channel of 1 to 4 digits.
    let channel = |hex: &str| {
        let n = hex.len();
        let v = (1..=4)
            .contains(&n)
            .then(|| u32::from_str_radix(hex, 16).ok());
        v.flatten().map(|v| (v << (16 - 4 * n)) >> 8)
    };
    let pixel = |r, g, b| Some(channel(r)? << 16 | channel(g)? << 8 | channel(b)?);
    if let Some(hex) = name.strip_prefix('#') {
        let n = hex.len() / 3;
        if hex.len() != 3 * n || !hex.is_ascii() {
            return None;
        }
        return pixel(&hex[..n], &hex[n..2 * n], &hex[2 * n..]);
    }
    if let Some(list) = name.strip_prefix("rgb:") {
        let mut parts = list.split('/');
        return pixel(parts.next()?, parts.next()?, parts.next()?);
    }
    // gray0 to gray100, rounded as the values of rgb.txt are.
    if let Some(percent) = name
        .strip_prefix("gray")
        .or_else(|| name.strip_prefix("grey"))
        .and_then(|p| p.parse::<u32>().ok())
    {
        return (percent <= 100).then(|| (f64::from(percent) * 2.55 + 0.5) as u32 * 0x010101);
    }
    let name = name.replace("grey", "gray");
    COLORS.iter().find(|c| c.0 == name).map(|c| c.1)
}

const COLORS: &[(&str, u32)] = &[
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("black", 0x000000),
    ("blue", 0x0000ff),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkorange", 0xff8c00),
    ("darkred", 0x8b0000),
    ("darkslategray", 0x2f4f4f),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("firebrick", 0xb22222),
    ("forestgreen", 0x228b22),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("gray", 0xbebebe),
    ("green", 0x00ff00),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lightblue", 0xadd8e6),
    ("lightcyan", 0xe0ffff),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("magenta", 0xff00ff),
    ("maroon", 0xb03060),
    ("mediumblue", 0x0000cd),
    ("midnightblue", 0x191970),
    ("moccasin", 0xffe4b5),
    ("navy", 0x000080),
    ("navyblue", 0x000080),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegreen", 0x98fb98),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("purple", 0xa020f0),
    ("red", 0xff0000),
    ("royalblue", 0x4169e1),
    ("salmon", 0xfa8072),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("wheat", 0xf5deb3),
    ("white", 0xffffff),
    ("whitesmoke", 0xf5f5f5),
    ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32),
];

#[cfg(test)]
mod tests {
    use super::color;

    #[test]
    fn colours_by_name_and_number() {
        assert_eq!(color(b"Slate Grey"), Some(0x708090));
        assert_eq!(color(b"gray50"), Some(0x7f7f7f));
        assert_eq!(color(b"#f00"), Some(0xf00000));
        assert_eq!(color(b"#123456"), Some(0x123456));
        assert_eq!(color(b"rgb:ff/80/00"), Some(0xff8000));
        assert_eq!(color(b"nonesuch"), None);
    }
}
