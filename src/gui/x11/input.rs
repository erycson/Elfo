//! Keyboard, pointer, focus, grabs and cursors: what Windows says, told as an X server does.

use super::xinput::{RAW_MOTION, Selection, Wire, raw_motion};
use super::*;
use std::collections::HashMap;

const KEY_PRESS: u32 = 1;
const KEY_RELEASE: u32 = 1 << 1;
const BUTTON_PRESS: u32 = 1 << 2;
const BUTTON_RELEASE: u32 = 1 << 3;
const ENTER_WINDOW: u32 = 1 << 4;
const LEAVE_WINDOW: u32 = 1 << 5;
const POINTER_MOTION: u32 = 1 << 6;
const BUTTON1_MOTION: u32 = 1 << 8;
const BUTTON_MOTION: u32 = 1 << 13;
const FOCUS_CHANGE: u32 = 1 << 21;
const OWNER_GRAB_BUTTON: u32 = 1 << 24;
/// Passive grabs: any button or key, any modifiers.
pub(super) const ANY_MODIFIER: u16 = 0x8000;
/// The glyph of the `cursor` font that is the arrow.
const ARROW: u32 = 68;
/// What a notch of the wheel adds to the values of `E_AXIS`.
const NOTCH: i32 = 10 * 256;

/// A cursor.
pub enum Shape {
    /// A glyph of the `cursor` font, shown as the matching cursor of Windows.
    System(u32),
    /// Premultiplied ARGB.
    Image {
        w: u32,
        h: u32,
        hot: (u32, u32),
        pixels: Vec<u32>,
    },
}

struct Grab {
    client: usize,
    window: u32,
    owner_events: bool,
    mask: u32,
    cursor: u32,
    /// Ends when the last button is up.
    implicit: bool,
    /// Started by a button or key grabbed beforehand: ends when it is up.
    passive: bool,
    /// The key of a passive keyboard grab.
    key: u8,
    /// Made through XInput 2: the events and the mask are of it.
    xi: bool,
    /// Holds the pointer's events after the press, until `AllowEvents`.
    sync: bool,
    /// The window the pointer may not leave (0: none).
    confine: u32,
}

/// The pointer while a synchronous grab holds it: the press that started the grab, which the
/// grabbing program may have sent on to whom it was meant for, and what Windows told since.
struct Frozen {
    button: u8,
    state: u16,
    events: Vec<[u32; 5]>,
}

/// The most events a frozen pointer keeps.
const MAX_FROZEN: usize = 4096;

/// What XIPassiveGrabDevice asks for one set of modifiers.
pub(super) struct XiPassive {
    pub client: usize,
    pub window: u32,
    pub detail: u8,
    pub modifiers: u16,
    pub owner_events: bool,
    pub mask: u32,
    pub cursor: u32,
    pub sync: bool,
}

struct Passive {
    client: usize,
    window: u32,
    /// Button or keycode; 0 is any.
    detail: u8,
    modifiers: u16,
    owner_events: bool,
    mask: u32,
    cursor: u32,
    xi: bool,
    sync: bool,
}

impl Passive {
    fn matches(&self, window: u32, detail: u8, modifiers: u16) -> bool {
        self.window == window
            && (self.detail == 0 || self.detail == detail)
            && (self.modifiers == ANY_MODIFIER || self.modifiers == modifiers)
    }
}

pub struct State {
    /// Four levels for each evdev code.
    keysyms: Vec<u32>,
    /// What `ChangeKeyboardMapping` put over the layout.
    changed: HashMap<u8, [u32; 4]>,
    /// Keycodes down.
    down: [u8; 32],
    held: u32,
    locked: u32,
    /// Buttons 1 to 5 down, as in the state of the events.
    buttons: u16,
    /// The window of Windows the pointer is over.
    pointer: Option<u32>,
    /// Position of the pointer on the screen.
    pub(super) root: (i32, i32),
    /// The deepest window under the pointer.
    under: u32,
    grab: Option<Grab>,
    keyboard: Option<Grab>,
    button_grabs: Vec<Passive>,
    key_grabs: Vec<Passive>,
    focus: u32,
    revert: u8,
    /// What is left of the wheel's notches, for each axis.
    wheel: [i32; 2],
    /// The cursor that shows nothing.
    blank: Rc<Shape>,
    /// The cursor each window of Windows was given.
    cursors: HashMap<u32, Option<Rc<Shape>>>,
    /// The XInput 2 events each client asked for.
    pub(super) xi: Vec<Selection>,
    frozen: Option<Frozen>,
    /// The clients told by XKB when the modifiers change.
    pub(super) state_notice: Vec<usize>,
    /// How far each axis of the wheel went, ever.
    scroll: [i64; 2],
}

impl State {
    pub fn new(keysyms: Vec<u32>) -> State {
        State {
            blank: Rc::new(Shape::Image {
                w: 0,
                h: 0,
                hot: (0, 0),
                pixels: Vec::new(),
            }),
            keysyms,
            changed: HashMap::new(),
            down: [0; 32],
            held: 0,
            locked: 0,
            buttons: 0,
            pointer: None,
            root: (0, 0),
            under: ROOT,
            grab: None,
            keyboard: None,
            button_grabs: Vec::new(),
            key_grabs: Vec::new(),
            focus: 1,
            revert: 1,
            wheel: [0; 2],
            frozen: None,
            cursors: HashMap::new(),
            xi: Vec::new(),
            state_notice: Vec::new(),
            scroll: [0; 2],
        }
    }

    /// The modifiers held and locked, and the buttons down.
    pub(super) fn modifiers(&self) -> (u32, u32, u16) {
        (self.held, self.locked, self.buttons)
    }

    /// Where a scroll axis is, in notches, as XInput 2 writes a fraction.
    pub(super) fn scrolled(&self, axis: usize) -> [u8; 8] {
        let value = (i128::from(self.scroll[axis]) << 32) / i128::from(NOTCH);
        let mut wire = [0; 8];
        wire[..4].copy_from_slice(&((value >> 32) as i32).to_le_bytes());
        wire[4..].copy_from_slice(&(value as u32).to_le_bytes());
        wire
    }

    fn has_altgr(&self) -> bool {
        // The keysym of the right Alt key is Mode_switch.
        self.keysyms.get(100 * 4) == Some(&0xff7e)
    }

    /// The modifier a key holds.
    fn modifier_of(&self, keycode: u8) -> u32 {
        match keycode {
            50 | 62 => 1,
            66 => 2,
            37 | 105 => 4,
            64 => 8,
            108 if self.has_altgr() => 128,
            108 => 8,
            133 | 134 => 64,
            _ => 0,
        }
    }
}

/// Who is told of a move from one window to another, in order, as the protocol lays out
/// both crossings and focus changes: (window, entering, detail). Each window comes as its
/// line up to the root, empty for no window.
fn transitions(up_from: &[u32], up_to: &[u32]) -> Vec<(u32, bool, u8)> {
    let (from, to) = (up_from.first(), up_to.first());
    // Details: Ancestor 0, Virtual 1, Inferior 2, Nonlinear 3, NonlinearVirtual 4.
    let inward = from.is_some_and(|w| up_to.contains(w));
    let outward = to.is_some_and(|w| up_from.contains(w));
    let (leave, leave_between, enter, enter_between) = if inward {
        (2, 1, 0, 1)
    } else if outward {
        (0, 1, 2, 1)
    } else {
        (3, 4, 3, 4)
    };
    let common = up_from.iter().find(|w| up_to.contains(w));
    let short = |w: &&u32| Some(*w) != common;
    let mut told = Vec::new();
    if let Some(&from) = from
        && (Some(&from) != common || inward)
    {
        told.push((from, false, leave));
        // Going inward there is nothing between: what is above `from` sees no change.
        if !inward {
            for &w in up_from.iter().skip(1).take_while(short) {
                told.push((w, false, leave_between));
            }
        }
    }
    if let Some(&to) = to
        && (Some(&to) != common || outward)
    {
        let above = up_to.iter().skip(1).take_while(short).filter(|_| !outward);
        let between: Vec<u32> = above.copied().collect();
        for &w in between.iter().rev() {
            told.push((w, true, enter_between));
        }
        told.push((to, true, enter));
    }
    told
}

/// An input or crossing event: the two kinds have the same layout but for the last two bytes.
struct Device {
    code: u8,
    detail: u8,
    last: [u8; 2],
}

impl X11 {
    // ───────────── from the window server ─────────────

    /// The pointer of an X drag moved over the server's window, to a place of the screen.
    pub(super) fn pointer_to_proxy(&mut self, x: i32, y: i32) {
        self.input.pointer = None;
        let moved = (x, y) != self.input.root;
        self.input.root = (x, y);
        self.pointer_moved_under();
        if moved {
            self.motion();
        }
    }

    /// The button of an X drag was released over the server's window.
    pub fn proxy_release(&mut self) {
        self.button(1, false);
        self.dnd.source = false;
    }

    pub fn host_event(&mut self, kind: u32, host: u32, a: i32, b: i32, c: u32) {
        // Also over the windows of others, where this one has no window.
        if kind == E_BUTTON && b == 0 {
            self.dnd.source = false;
        }
        let Some(window) = self.hosted(host) else {
            return;
        };
        if matches!(kind, E_ENTER | E_LEAVE | E_MOTION | E_BUTTON | E_AXIS)
            && let Some(f) = &mut self.input.frozen
        {
            if f.events.len() < MAX_FROZEN {
                f.events.push([kind, host, a as u32, b as u32, c]);
            }
            return;
        }
        if window == ROOT {
            if self.desktop_event(kind) {
                return;
            }
            // The window manager says which window has the focus.
            if kind == E_FOCUS {
                if a != 0 {
                    self.selection.windows = c;
                } else {
                    self.input.down = [0; 32];
                }
                return;
            }
        }
        match kind {
            E_CONFIGURE => self.resized_by_user(window, a, b, c),
            E_MOVE => self.moved_by_user(window, a, b),
            E_CLOSE => self.close_requested(window),
            E_ENTER | E_MOTION => {
                self.input.pointer = Some(host);
                let (x, y) = self.origin(window);
                let to = (x + a, y + b);
                let at = self.fixes.barred(self.input.root, to);
                if at != to {
                    server::request(WARP, &[at.0 as u32, at.1 as u32], &[]);
                }
                let moved = at != self.input.root;
                self.input.root = at;
                self.pointer_moved_under();
                // Entering at a new place moves the pointer too: the motion Windows
                // tells next is at the same one.
                if moved {
                    self.motion();
                }
            }
            E_LEAVE => {
                if self.input.pointer == Some(host) && self.input.buttons == 0 {
                    self.input.pointer = None;
                    self.pointer_moved_under();
                }
            }
            E_BUTTON => {
                let button = match a {
                    0x110 => 1,
                    0x111 => 3,
                    _ => 2,
                };
                self.button(button, b != 0);
            }
            E_AXIS => {
                let axis = usize::from(a != 0);
                self.input.scroll[axis] = self.input.scroll[axis].saturating_add(b.into());
                self.scroll_motion(axis);
                self.input.wheel[axis] = self.input.wheel[axis].saturating_add(b);
                while self.input.wheel[axis].abs() >= NOTCH {
                    let down = self.input.wheel[axis] > 0;
                    self.input.wheel[axis] -= if down { NOTCH } else { -NOTCH };
                    // 4 up, 5 down, 6 left, 7 right.
                    let button = 4 + 2 * axis as u8 + u8::from(down);
                    self.button(button, true);
                    self.button(button, false);
                }
            }
            E_FOCUS => {
                if a != 0 {
                    self.selection.windows = c;
                    self.focused_by_user(window);
                } else if self.focus_top() == Some(window) {
                    self.input.keyboard = None;
                    self.input.down = [0; 32];
                    self.set_focus(0, 0);
                }
            }
            E_KEY => {
                let keycode = (a as u32).saturating_add(8);
                if let Ok(keycode) = u8::try_from(keycode) {
                    // A repeat is a release and a press, as with the X autorepeat.
                    if b == 2 {
                        self.key(keycode, false);
                    }
                    self.key(keycode, b != 0);
                }
            }
            E_MODIFIERS => {
                let now = (a as u32, b as u32);
                if now != (self.input.held, self.input.locked) {
                    (self.input.held, self.input.locked) = now;
                    self.xkb_state_changed();
                }
            }
            // Something else than the program got the click: a menu that grabbed the pointer
            // sees a click outside of it, and closes.
            E_POPUP_DONE if a == 0 && self.input.grab.as_ref().is_some_and(|g| !g.implicit) => {
                self.input.root = (-1, -1);
                self.input.pointer = None;
                self.pointer_moved_under();
                self.button(1, true);
                self.button(1, false);
            }
            _ => {}
        }
    }

    fn resized_by_user(&mut self, window: u32, width: i32, height: i32, states: u32) {
        self.note_window_states(window, states);
        let (width, height) = (width.clamp(1, 32767), height.clamp(1, 32767));
        let Some(w) = self.window_mut(window) else {
            return;
        };
        let had = (w.w, w.h);
        if had == (width, height) {
            return;
        }
        (w.w, w.h) = (width, height);
        w.img.resize(width, height);
        let area = w.rect();
        self.clear_resized(window, had);
        self.tell_position(window);
        self.expose(window, area);
        self.damage_all(window);
    }

    fn moved_by_user(&mut self, window: u32, x: i32, y: i32) {
        let Some(w) = self.window_mut(window) else {
            return;
        };
        let at = (x - w.border, y - w.border);
        if (w.x, w.y) == at {
            return;
        }
        (w.x, w.y) = at;
        w.placed = (x, y);
        self.configure_notify(window, true);
    }

    fn close_requested(&mut self, window: u32) {
        let delete = self.intern("WM_DELETE_WINDOW");
        if self.speaks(window, delete) {
            self.protocol_message(window, delete);
        } else if let Some(i) = self.client_of(window) {
            self.disconnect(i);
        }
    }

    fn focused_by_user(&mut self, window: u32) {
        // Where the program had put the focus inside the window stays.
        if self.focus_top() != Some(window) {
            self.set_focus(window, 2);
        }
        let take = self.intern("WM_TAKE_FOCUS");
        if self.speaks(window, take) {
            self.protocol_message(window, take);
        }
        let active = self.intern("_NET_ACTIVE_WINDOW");
        let kind = self.intern("WINDOW");
        let _ = self.change_property(ROOT, active, kind, 32, 0, &window.to_le_bytes());
    }

    fn focus_top(&self) -> Option<u32> {
        self.toplevel(self.input.focus).map(|t| t.0)
    }

    // ───────────── the tree ─────────────

    /// Position of a window on the screen.
    pub(super) fn origin(&self, mut id: u32) -> (i32, i32) {
        let (mut x, mut y) = (0, 0);
        for _ in 0..64 {
            let Some(w) = self.window(id).filter(|_| id != ROOT) else {
                break;
            };
            x += w.x + w.border;
            y += w.y + w.border;
            id = w.parent;
        }
        (x, y)
    }

    /// The topmost mapped child of `window` at a point of it, or 0.
    pub(super) fn child_at(&self, window: u32, x: i32, y: i32) -> u32 {
        let Some(w) = self.window(window) else {
            return 0;
        };
        w.children
            .iter()
            .rev()
            .find(|&&c| {
                c != CLIP_WINDOW
                    && self.window(c).is_some_and(|c| {
                        c.mapped
                            && x >= c.x
                            && y >= c.y
                            && x < c.x + c.w + 2 * c.border
                            && y < c.y + c.h + 2 * c.border
                            && c.takes_input(x - c.x - c.border, y - c.y - c.border)
                    })
            })
            .copied()
            .unwrap_or(0)
    }

    /// The deepest window at the pointer. Only Windows knows which window is on top, so the
    /// search starts at the one it named.
    pub(super) fn pointer_window(&self) -> u32 {
        if self.proxied() {
            return super::dnd::PROXY;
        }
        let Some(mut at) = self.input.pointer.and_then(|h| self.hosted(h)) else {
            return ROOT;
        };
        let (rx, ry) = self.input.root;
        let (x, y) = self.origin(at);
        if !self.window(at).is_some_and(|w| {
            rx >= x && ry >= y && rx < x + w.w && ry < y + w.h && w.takes_input(rx - x, ry - y)
        }) {
            return ROOT;
        }
        for _ in 0..64 {
            let (x, y) = self.origin(at);
            match self.child_at(at, rx - x, ry - y) {
                0 => break,
                child => at = child,
            }
        }
        at
    }

    /// The window and its ancestors, up to the root.
    fn ancestors(&self, mut id: u32) -> Vec<u32> {
        let mut list = Vec::new();
        while list.len() < 64 && self.window(id).is_some() {
            list.push(id);
            if id == ROOT {
                break;
            }
            id = self.window(id).map_or(0, |w| w.parent);
        }
        list
    }

    // ───────────── events ─────────────

    fn state_bits(&self) -> u16 {
        ((self.input.held | self.input.locked) & 0xff) as u16 | self.input.buttons
    }

    /// The child of `window` on the way to `source`, or 0.
    fn child_towards(&self, window: u32, source: u32) -> u32 {
        self.ancestors(source)
            .iter()
            .take_while(|&&w| w != window)
            .last()
            .filter(|&&w| self.window(w).is_some_and(|w| w.parent == window))
            .copied()
            .unwrap_or(0)
    }

    fn bytes(&self, event: &Device, window: u32, source: u32, state: u16) -> [u8; 32] {
        let child = self.child_towards(window, source);
        let (x, y) = self.origin(window);
        let (rx, ry) = self.input.root;
        let mut e = [0u8; 32];
        e[0] = event.code;
        e[1] = event.detail;
        e[4..8].copy_from_slice(&self.now().to_le_bytes());
        e[8..12].copy_from_slice(&ROOT.to_le_bytes());
        e[12..16].copy_from_slice(&window.to_le_bytes());
        e[16..20].copy_from_slice(&child.to_le_bytes());
        for (at, v) in [(20, rx), (22, ry), (24, rx - x), (26, ry - y)] {
            e[at..at + 2].copy_from_slice(&(v as i16).to_le_bytes());
        }
        e[28..30].copy_from_slice(&state.to_le_bytes());
        e[30..32].copy_from_slice(&event.last);
        e
    }

    /// Where an event of `want` from `source` goes: the first window up with someone asking
    /// for it, unless one stops it.
    fn propagate(&self, source: u32, want: u32) -> Option<u32> {
        for id in self.ancestors(source) {
            let w = self.window(id)?;
            if w.mask() & want != 0 {
                return Some(id);
            }
            if w.dont_propagate & want != 0 {
                break;
            }
        }
        None
    }

    /// An XInput 2 event of `window`, with the state of the pointer and the keyboard.
    fn wire(&self, evtype: u8, detail: u8, window: u32, source: u32, state: u16) -> Wire {
        let (x, y) = self.origin(window);
        let (rx, ry) = self.input.root;
        let mods = u32::from(state & 0xff);
        let locked = self.input.locked & 0xff;
        Wire {
            evtype,
            detail,
            time: self.now(),
            event: window,
            child: self.child_towards(window, source),
            root: (rx, ry),
            at: (rx - x, ry - y),
            buttons: state,
            mods: (mods & !locked, locked, mods),
            focus: self.ancestors(window).contains(&self.input.focus),
            // The buttons of the wheel stand for the scroll axes already told.
            flags: if matches!(evtype, 4 | 5) && detail >= 4 {
                1 << 16
            } else {
                0
            },
            scroll: None,
        }
    }

    /// The clients that asked a window for an XInput 2 event, and their mask.
    fn selectors(&self, window: u32, evtype: u8) -> Vec<(usize, u32)> {
        self.input
            .xi
            .iter()
            .filter(|s| s.window == window && s.takes(evtype))
            .map(|s| (s.client, s.mask))
            .collect()
    }

    /// The first window up where someone asks for the event, through XInput 2 (true) or
    /// the core protocol: the one hides the other.
    fn target(&self, source: u32, evtype: u8, want: u32) -> Option<(u32, bool)> {
        for id in self.ancestors(source) {
            let w = self.window(id)?;
            if self
                .input
                .xi
                .iter()
                .any(|s| s.window == id && s.takes(evtype))
            {
                return Some((id, true));
            }
            if w.mask() & want != 0 {
                return Some((id, false));
            }
            if w.dont_propagate & want != 0 {
                break;
            }
        }
        None
    }

    /// Where the event of a grab made through XInput 2 goes, or of none at all.
    fn xi_window(&self, source: u32, evtype: u8, want: u32, grab: &Grab) -> Option<u32> {
        let own = self
            .target(source, evtype, want)
            .filter(|&(w, xi)| {
                grab.owner_events
                    && xi
                    && self.selectors(w, evtype).iter().any(|s| s.0 == grab.client)
            })
            .map(|t| t.0);
        own.or_else(|| (grab.mask & (1 << evtype) != 0).then_some(grab.window))
    }

    /// Tells XInput 2 where the wheel is now: programs that use it scroll by this.
    fn scroll_motion(&mut self, axis: usize) {
        const MOTION: u8 = 6;
        let under = self.input.under;
        let to: Vec<(usize, u32)> = match &self.input.grab {
            Some(g) if g.xi => self
                .xi_window(under, MOTION, POINTER_MOTION, g)
                .map(|w| (g.client, w))
                .into_iter()
                .collect(),
            Some(_) => return,
            None => match self.target(under, MOTION, POINTER_MOTION) {
                Some((w, true)) => self.selectors(w, MOTION).iter().map(|s| (s.0, w)).collect(),
                _ => return,
            },
        };
        for (client, window) in to {
            let mut wire = self.wire(MOTION, 0, window, under, self.state_bits());
            wire.scroll = Some((axis, self.input.scrolled(axis)));
            self.long_event(client, &wire.bytes());
        }
    }

    /// Sends a button, key or motion event, as the grab in force says.
    fn send_device(&mut self, event: &Device, source: u32, want: u32, state: u16, key: bool) {
        // The codes of the core events are the types of XInput 2.
        let (evtype, detail) = (event.code, event.detail);
        let grab = if key {
            &self.input.keyboard
        } else {
            &self.input.grab
        };
        let Some(g) = grab else {
            match self.target(source, evtype, want) {
                Some((window, true)) => {
                    let wire = self.wire(evtype, detail, window, source, state).bytes();
                    for (client, _) in self.selectors(window, evtype) {
                        self.long_event(client, &wire);
                    }
                }
                Some((window, false)) => {
                    let bytes = self.bytes(event, window, source, state);
                    self.deliver(window, want, bytes);
                }
                None => {}
            }
            return;
        };
        if g.xi {
            let client = g.client;
            if let Some(window) = self.xi_window(source, evtype, want, g) {
                let wire = self.wire(evtype, detail, window, source, state).bytes();
                self.long_event(client, &wire);
            }
            return;
        }
        let normal = self.propagate(source, want);
        let (client, grabbed, mask) = (g.client, g.window, g.mask);
        let own = normal.filter(|&w| {
            g.owner_events
                && self
                    .window(w)
                    .is_some_and(|w| w.masks.iter().any(|m| m.0 == client && m.1 & want != 0))
        });
        let window = match own {
            Some(w) => w,
            None if key || mask & want != 0 => grabbed,
            None => return,
        };
        let bytes = self.bytes(event, window, source, state);
        self.event(client, bytes);
    }

    fn motion(&mut self) {
        let buttons = self.input.buttons;
        let mut want = POINTER_MOTION;
        if buttons != 0 {
            want |= BUTTON_MOTION;
            for k in 0..5 {
                if buttons & (0x100 << k) != 0 {
                    want |= BUTTON1_MOTION << k;
                }
            }
        }
        let event = Device {
            code: xproto::MOTION_NOTIFY_EVENT,
            detail: 0,
            last: [1, 0],
        };
        let (under, state) = (self.input.under, self.state_bits());
        self.send_device(&event, under, want, state, false);
    }

    pub(super) fn button(&mut self, button: u8, pressed: bool) {
        let state = self.state_bits();
        let bit = if button <= 5 { 0x80u16 << button } else { 0 };
        if pressed {
            self.input.buttons |= bit;
        } else {
            self.input.buttons &= !bit;
        }
        let under = self.input.under;
        if pressed && self.input.grab.is_none() {
            self.start_button_grab(button, state, None);
            if self.input.grab.as_ref().is_some_and(|g| g.sync) {
                self.input.frozen = Some(Frozen {
                    button,
                    state,
                    events: Vec::new(),
                });
            }
        }
        let (code, want) = if pressed {
            (xproto::BUTTON_PRESS_EVENT, BUTTON_PRESS)
        } else {
            (xproto::BUTTON_RELEASE_EVENT, BUTTON_RELEASE)
        };
        let event = Device {
            code,
            detail: button,
            last: [1, 0],
        };
        self.send_device(&event, under, want, state, false);
        let ends = self
            .input
            .grab
            .as_ref()
            .is_some_and(|g| (g.implicit || g.passive) && self.input.buttons == 0);
        if !pressed && ends {
            self.input.grab = None;
            self.pointer_moved_under();
            self.update_cursor();
        }
    }

    /// `AllowEvents`: the pointer a synchronous grab of the client holds goes on. Replaying
    /// (mode 2) ends the grab and gives the press again, past that grab's window.
    pub(super) fn allow_events(&mut self, client: usize, mode: u8) {
        let Some(g) = self.input.grab.as_ref().filter(|g| g.client == client) else {
            return;
        };
        let window = g.window;
        let Some(frozen) = self.input.frozen.take() else {
            return;
        };
        if mode == 2 {
            self.input.grab = None;
            let (button, state) = (frozen.button, frozen.state);
            self.start_button_grab(button, state, Some(window));
            let event = Device {
                code: xproto::BUTTON_PRESS_EVENT,
                detail: button,
                last: [1, 0],
            };
            let under = self.input.under;
            self.send_device(&event, under, BUTTON_PRESS, state, false);
            self.update_cursor();
        }
        self.thaw(frozen.events);
    }

    /// Takes what Windows told while the pointer was frozen.
    fn thaw(&mut self, events: Vec<[u32; 5]>) {
        for [kind, host, a, b, c] in events {
            self.host_event(kind, host, a as i32, b as i32, c);
        }
    }

    /// The grab a button press starts: one made beforehand, or the window that gets it. A
    /// replayed press passes the grabs of `past` and of the windows above it.
    fn start_button_grab(&mut self, button: u8, state: u16, past: Option<u32>) {
        let under = self.input.under;
        let passed = past.map_or_else(Vec::new, |w| self.ancestors(w));
        let passive = self.ancestors(under).iter().rev().find_map(|&w| {
            if passed.contains(&w) {
                return None;
            }
            self.input
                .button_grabs
                .iter()
                .find(|p| p.matches(w, button, state & 0xff))
        });
        let grab = if let Some(p) = passive {
            Some(Grab {
                client: p.client,
                window: p.window,
                owner_events: p.owner_events,
                mask: p.mask,
                cursor: p.cursor,
                implicit: false,
                passive: true,
                key: 0,
                xi: p.xi,
                sync: p.sync,
                confine: 0,
            })
        } else {
            let press = xproto::BUTTON_PRESS_EVENT;
            self.target(under, press, BUTTON_PRESS)
                .and_then(|(window, xi)| {
                    let (client, mask) = if xi {
                        *self.selectors(window, press).first()?
                    } else {
                        *self
                            .window(window)?
                            .masks
                            .iter()
                            .find(|m| m.1 & BUTTON_PRESS != 0)?
                    };
                    Some(Grab {
                        client,
                        window,
                        owner_events: !xi && mask & OWNER_GRAB_BUTTON != 0,
                        mask,
                        cursor: 0,
                        implicit: true,
                        passive: false,
                        key: 0,
                        xi,
                        sync: false,
                        confine: 0,
                    })
                })
        };
        self.input.grab = grab;
        self.update_cursor();
    }

    fn key(&mut self, keycode: u8, pressed: bool) {
        // The state of Windows already has this key; the event tells the one before it.
        let own = self.input.modifier_of(keycode) as u16;
        let mut state = self.state_bits();
        if own != 2 {
            state = if pressed { state & !own } else { state | own };
        }
        let at = usize::from(keycode / 8);
        let bit = 1 << (keycode % 8);
        if pressed {
            self.input.down[at] |= bit;
        } else {
            self.input.down[at] &= !bit;
        }
        let under = self.input.under;
        let source = match self.input.focus {
            0 if self.input.keyboard.is_none() => return,
            0 | 1 => under,
            focus if self.ancestors(under).contains(&focus) => under,
            focus => focus,
        };
        if pressed && self.input.keyboard.is_none() {
            let passive = self.ancestors(source).iter().rev().find_map(|&w| {
                self.input
                    .key_grabs
                    .iter()
                    .find(|p| p.matches(w, keycode, state & 0xff))
            });
            if let Some(p) = passive {
                self.input.keyboard = Some(Grab {
                    client: p.client,
                    window: p.window,
                    owner_events: p.owner_events,
                    mask: KEY_PRESS | KEY_RELEASE,
                    cursor: 0,
                    implicit: false,
                    passive: true,
                    key: keycode,
                    xi: p.xi,
                    sync: false,
                    confine: 0,
                });
            }
        }
        let (code, want) = if pressed {
            (xproto::KEY_PRESS_EVENT, KEY_PRESS)
        } else {
            (xproto::KEY_RELEASE_EVENT, KEY_RELEASE)
        };
        let event = Device {
            code,
            detail: keycode,
            last: [1, 0],
        };
        self.send_device(&event, source, want, state, true);
        if !pressed
            && self
                .input
                .keyboard
                .as_ref()
                .is_some_and(|g| g.passive && g.key == keycode)
        {
            self.input.keyboard = None;
        }
    }

    /// Finds the window under the pointer again, and tells of the crossing.
    pub(super) fn pointer_moved_under(&mut self) {
        let now = self.pointer_window();
        let old = self.input.under;
        if now != old {
            self.input.under = now;
            self.crossing(old, now);
        }
        self.update_cursor();
    }

    fn crossing(&mut self, from: u32, to: u32) {
        let (up_from, up_to) = (self.ancestors(from), self.ancestors(to));
        for (window, entering, detail) in transitions(&up_from, &up_to) {
            let code = if entering {
                xproto::ENTER_NOTIFY_EVENT
            } else {
                xproto::LEAVE_NOTIFY_EVENT
            };
            self.cross(window, code, detail);
        }
    }

    fn cross(&mut self, window: u32, code: u8, detail: u8) {
        let want = if code == xproto::ENTER_NOTIFY_EVENT {
            ENTER_WINDOW
        } else {
            LEAVE_WINDOW
        };
        // Mode normal; same screen, and focus.
        let focus = u8::from(self.ancestors(window).contains(&self.input.focus));
        let event = Device {
            code,
            detail,
            last: [0, 2 | focus],
        };
        let bytes = self.bytes(&event, window, window, self.state_bits());
        let wire = self
            .wire(code, detail, window, window, self.state_bits())
            .bytes();
        let selectors = self.selectors(window, code);
        match &self.input.grab {
            Some(g) if !g.owner_events => {
                if g.window != window {
                    return;
                }
                let (client, mask, xi) = (g.client, g.mask, g.xi);
                if xi && mask & (1 << code) != 0 {
                    self.long_event(client, &wire);
                } else if !xi && mask & want != 0 {
                    self.event(client, bytes);
                }
            }
            _ => {
                self.deliver(window, want, bytes);
                for (client, _) in selectors {
                    self.long_event(client, &wire);
                }
            }
        }
    }

    // ───────────── focus ─────────────

    pub(super) fn focus(&self) -> (u32, u8) {
        (self.input.focus, self.input.revert)
    }

    pub(super) fn set_focus(&mut self, focus: u32, revert: u8) {
        let old = self.input.focus;
        self.input.revert = revert;
        if old == focus {
            return;
        }
        self.input.focus = focus;
        // A window whose own child takes the focus is told that it stays inside it: window
        // managers would take it for lost otherwise (GTK focuses a child of its windows).
        // `None` (0) and `PointerRoot` (1) are no window.
        let line = |w: u32| {
            if w > 1 { self.ancestors(w) } else { Vec::new() }
        };
        let (up_from, up_to) = (line(old), line(focus));
        for (window, entering, detail) in transitions(&up_from, &up_to) {
            let code = if entering {
                xproto::FOCUS_IN_EVENT
            } else {
                xproto::FOCUS_OUT_EVENT
            };
            let event = xproto::FocusInEvent {
                response_type: code,
                detail: xproto::NotifyDetail::from(detail),
                sequence: 0,
                event: window,
                mode: xproto::NotifyMode::NORMAL,
            };
            self.deliver(window, FOCUS_CHANGE, event.into());
            let wire = self
                .wire(code, detail, window, window, self.state_bits())
                .bytes();
            for (client, _) in self.selectors(window, code) {
                self.long_event(client, &wire);
            }
        }
    }

    // ───────────── the mouse of a game ─────────────

    /// The windows of Windows whose mouse a program holds, and how (`LOCK_*`).
    pub fn locks(&self) -> HashMap<u32, u32> {
        let confined = self.input.grab.as_ref().map_or(0, |g| g.confine);
        let watched = self
            .input
            .xi
            .iter()
            .any(|s| s.window == ROOT && s.takes(RAW_MOTION));
        let mut held = HashMap::new();
        if watched {
            held.extend(self.shown.keys().map(|&host| (host, LOCK_WATCH)));
        }
        // The window of Windows of the confining window, or of one above it.
        let mut at = confined;
        while at != 0 && at != ROOT {
            let Some(w) = self.window(at) else {
                break;
            };
            if let Some(host) = w.host {
                held.insert(host, LOCK_INSIDE);
                break;
            }
            at = w.parent;
        }
        held
    }

    /// The mouse moved by so much: XI2's raw motion, told to who asked on the root window.
    pub fn relative(&mut self, dx: i32, dy: i32) {
        let asked = self
            .input
            .xi
            .iter()
            .filter(|s| s.window == ROOT && s.takes(RAW_MOTION))
            .map(|s| s.client);
        let mut clients: Vec<usize> = asked.collect();
        clients.sort_unstable();
        clients.dedup();
        let wire = raw_motion(self.now(), dx, dy);
        for client in clients {
            self.long_event(client, &wire);
        }
    }

    // ───────────── grabs ─────────────

    pub(super) fn grab_pointer(
        &mut self,
        client: usize,
        window: u32,
        owner_events: bool,
        mask: u32,
        cursor: u32,
        confine: u32,
    ) -> xproto::GrabStatus {
        if self
            .input
            .grab
            .as_ref()
            .is_some_and(|g| g.client != client && !g.implicit)
        {
            return xproto::GrabStatus::ALREADY_GRABBED;
        }
        if !self.viewable(window) {
            return xproto::GrabStatus::NOT_VIEWABLE;
        }
        self.input.grab = Some(Grab {
            client,
            window,
            owner_events,
            mask,
            cursor,
            implicit: false,
            passive: false,
            key: 0,
            xi: false,
            sync: false,
            confine,
        });
        self.update_cursor();
        xproto::GrabStatus::SUCCESS
    }

    pub(super) fn ungrab_pointer(&mut self, client: usize) {
        if self.input.grab.as_ref().is_some_and(|g| g.client == client) {
            self.input.grab = None;
            self.update_cursor();
            if let Some(frozen) = self.input.frozen.take() {
                self.thaw(frozen.events);
            }
        }
    }

    pub(super) fn change_grab(&mut self, client: usize, cursor: u32, mask: u32) {
        if let Some(g) = self.input.grab.as_mut().filter(|g| g.client == client) {
            (g.cursor, g.mask) = (cursor, mask);
            self.update_cursor();
        }
    }

    pub(super) fn grab_keyboard(
        &mut self,
        client: usize,
        window: u32,
        owner_events: bool,
    ) -> xproto::GrabStatus {
        if self
            .input
            .keyboard
            .as_ref()
            .is_some_and(|g| g.client != client && !g.passive)
        {
            return xproto::GrabStatus::ALREADY_GRABBED;
        }
        self.input.keyboard = Some(Grab {
            client,
            window,
            owner_events,
            mask: KEY_PRESS | KEY_RELEASE,
            cursor: 0,
            implicit: false,
            passive: false,
            key: 0,
            xi: false,
            sync: false,
            confine: 0,
        });
        xproto::GrabStatus::SUCCESS
    }

    /// XIGrabDevice: a grab of the pointer or the keyboard whose events are of XInput 2.
    pub(super) fn xi_grab(
        &mut self,
        client: usize,
        window: u32,
        device: u16,
        owner_events: bool,
        mask: u32,
        cursor: u32,
    ) -> u8 {
        let keyboard = matches!(device, 3 | 5);
        let status = if keyboard {
            self.grab_keyboard(client, window, owner_events)
        } else {
            self.grab_pointer(client, window, owner_events, mask, cursor, 0)
        };
        let grab = if keyboard {
            &mut self.input.keyboard
        } else {
            &mut self.input.grab
        };
        if status == xproto::GrabStatus::SUCCESS
            && let Some(g) = grab
        {
            (g.xi, g.mask) = (true, mask);
        }
        status.into()
    }

    pub(super) fn ungrab_keyboard(&mut self, client: usize) {
        if self
            .input
            .keyboard
            .as_ref()
            .is_some_and(|g| g.client == client)
        {
            self.input.keyboard = None;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn grab_button(
        &mut self,
        client: usize,
        window: u32,
        button: u8,
        modifiers: u16,
        owner_events: bool,
        mask: u32,
        cursor: u32,
        sync: bool,
    ) {
        self.ungrab_button(window, button, modifiers);
        self.input.button_grabs.push(Passive {
            client,
            window,
            detail: button,
            modifiers,
            owner_events,
            mask,
            cursor,
            xi: false,
            sync,
        });
    }

    pub(super) fn ungrab_button(&mut self, window: u32, button: u8, modifiers: u16) {
        self.input.button_grabs.retain(|p| {
            !(p.window == window
                && (button == 0 || p.detail == button)
                && (modifiers == ANY_MODIFIER || p.modifiers == modifiers))
        });
    }

    pub(super) fn grab_key(
        &mut self,
        client: usize,
        window: u32,
        key: u8,
        modifiers: u16,
        owner_events: bool,
    ) {
        self.ungrab_key(window, key, modifiers);
        self.input.key_grabs.push(Passive {
            client,
            window,
            detail: key,
            modifiers,
            owner_events,
            mask: KEY_PRESS | KEY_RELEASE,
            cursor: 0,
            xi: false,
            sync: false,
        });
    }

    pub(super) fn ungrab_key(&mut self, window: u32, key: u8, modifiers: u16) {
        self.input.key_grabs.retain(|p| {
            !(p.window == window
                && (key == 0 || p.detail == key)
                && (modifiers == ANY_MODIFIER || p.modifiers == modifiers))
        });
    }

    /// XIPassiveGrabDevice of a button or a key: the grab of the core protocol, with events
    /// of XInput 2.
    pub(super) fn xi_passive_grab(&mut self, key: bool, grab: XiPassive) {
        let XiPassive {
            client,
            window,
            detail,
            modifiers,
            owner_events,
            mask,
            cursor,
            sync,
        } = grab;
        if key {
            self.grab_key(client, window, detail, modifiers, owner_events);
        } else {
            self.grab_button(
                client,
                window,
                detail,
                modifiers,
                owner_events,
                mask,
                cursor,
                sync,
            );
        }
        let list = if key {
            &mut self.input.key_grabs
        } else {
            &mut self.input.button_grabs
        };
        if let Some(p) = list.last_mut() {
            (p.xi, p.mask) = (true, mask);
        }
    }

    // ───────────── what changed around ─────────────

    /// A window stopped being shown: it cannot keep grabs or the focus.
    pub(super) fn unviewable(&mut self, window: u32) {
        let gone = |x: &X11, g: &Option<Grab>| g.as_ref().is_some_and(|g| !x.viewable(g.window));
        if gone(self, &self.input.grab) {
            self.input.grab = None;
        }
        if gone(self, &self.input.keyboard) {
            self.input.keyboard = None;
        }
        if self.input.focus > 1 && !self.viewable(self.input.focus) {
            let to = match self.input.revert {
                0 => 0,
                1 => 1,
                _ => {
                    let parent = self.window(window).map_or(ROOT, |w| w.parent);
                    if parent != ROOT && self.viewable(parent) {
                        parent
                    } else {
                        1
                    }
                }
            };
            self.set_focus(to, 0);
        }
        self.pointer_moved_under();
    }

    pub(super) fn window_destroyed(&mut self, window: u32) {
        self.input.xi.retain(|s| s.window != window);
        self.input.button_grabs.retain(|p| p.window != window);
        self.input.key_grabs.retain(|p| p.window != window);
        if self.input.under == window {
            self.input.under = ROOT;
        }
        if self.input.focus == window {
            self.input.focus = 1;
        }
        self.forget_window_selections(window);
        self.fixes.forget_window(window);
        self.randr.forget_window(window);
    }

    pub(super) fn host_window_gone(&mut self, host: u32) {
        if self.input.pointer == Some(host) {
            self.input.pointer = None;
            self.input.buttons = 0;
            self.input.grab.take_if(|g| g.implicit || g.passive);
        }
        self.input.cursors.remove(&host);
    }

    pub(super) fn forget_client_input(&mut self, client: usize) {
        if self.input.grab.take_if(|g| g.client == client).is_some() {
            self.input.frozen = None;
        }
        self.input.keyboard.take_if(|g| g.client == client);
        self.input.xi.retain(|s| s.client != client);
        self.input.state_notice.retain(|&c| c != client);
        self.input.button_grabs.retain(|p| p.client != client);
        self.input.key_grabs.retain(|p| p.client != client);
        self.pointer_moved_under();
    }

    // ───────────── queries and keyboard ─────────────

    pub(super) fn query_pointer(&mut self, i: usize, window: u32) {
        let (x, y) = self.origin(window);
        let (rx, ry) = self.input.root;
        let child = self.child_at(window, rx - x, ry - y);
        let mask = self.state_bits();
        self.reply(
            i,
            &xproto::QueryPointerReply {
                same_screen: true,
                sequence: 0,
                length: 0,
                root: ROOT,
                child,
                root_x: rx as i16,
                root_y: ry as i16,
                win_x: (rx - x) as i16,
                win_y: (ry - y) as i16,
                mask: mask.into(),
            },
        );
    }

    pub(super) fn keys_down(&self) -> [u8; 32] {
        self.input.down
    }

    pub(super) fn keyboard_mapping(&self, first: u8, count: u8) -> Vec<u32> {
        (0..u32::from(count))
            .flat_map(|k| {
                let code = u32::from(first) + k;
                let changed = u8::try_from(code)
                    .ok()
                    .and_then(|c| self.input.changed.get(&c));
                let at = (code as usize).wrapping_sub(8).saturating_mul(4);
                match changed {
                    Some(&c) => c,
                    None => self
                        .input
                        .keysyms
                        .get(at..at.saturating_add(4))
                        .and_then(|s| s.try_into().ok())
                        .unwrap_or_default(),
                }
            })
            .collect()
    }

    pub(super) fn change_keyboard_mapping(
        &mut self,
        first: u8,
        count: u8,
        per: u8,
        keysyms: &[u32],
    ) {
        if per == 0 {
            return;
        }
        for (k, row) in keysyms
            .chunks(usize::from(per))
            .take(usize::from(count))
            .enumerate()
        {
            let Ok(code) = u8::try_from(usize::from(first) + k) else {
                break;
            };
            let mut levels = [0; 4];
            let n = row.len().min(4);
            levels[..n].copy_from_slice(&row[..n]);
            self.input.changed.insert(code, levels);
        }
        let event = xproto::MappingNotifyEvent {
            response_type: xproto::MAPPING_NOTIFY_EVENT,
            sequence: 0,
            request: xproto::Mapping::KEYBOARD,
            first_keycode: first,
            count,
        };
        let bytes: [u8; 32] = event.into();
        for i in 0..self.clients.len() {
            if self.clients[i].as_ref().is_some_and(|c| c.ready) {
                self.event(i, bytes);
            }
        }
    }

    /// Two keys for each of the eight modifiers.
    pub(super) fn modifier_mapping(&self) -> Vec<u8> {
        let (mod1, mod5) = if self.input.has_altgr() {
            (0, 108)
        } else {
            (108, 0)
        };
        vec![
            50, 62, 66, 0, 37, 105, 64, mod1, 0, 0, 0, 0, 133, 134, mod5, 0,
        ]
    }

    // ───────────── cursors ─────────────

    pub(super) fn create_cursor(&mut self, i: usize, r: &xproto::CreateCursorRequest) -> Result {
        self.free_id(i, r.cid)?;
        let source = self.image(r.source)?;
        let mask = match r.mask {
            0 => None,
            id => Some(self.image(id)?),
        };
        let (w, h) = (source.w, source.h);
        if source.depth != 1 || mask.is_some_and(|m| m.depth != 1 || m.w != w || m.h != h) {
            return Err(Error(MATCH, r.source));
        }
        let colour = |red: u16, green: u16, blue: u16| {
            0xff00_0000
                | u32::from(red >> 8) << 16
                | u32::from(green >> 8) << 8
                | u32::from(blue >> 8)
        };
        let fore = colour(r.fore_red, r.fore_green, r.fore_blue);
        let back = colour(r.back_red, r.back_green, r.back_blue);
        let pixels = source
            .px
            .iter()
            .enumerate()
            .map(|(k, &p)| {
                if mask.is_some_and(|m| m.px[k] == 0) {
                    0
                } else if p != 0 {
                    fore
                } else {
                    back
                }
            })
            .collect();
        let shape = Shape::Image {
            w: w as u32,
            h: h as u32,
            hot: (r.x.into(), r.y.into()),
            pixels,
        };
        self.resources
            .insert(r.cid, Resource::Cursor(Rc::new(shape)));
        Ok(())
    }

    pub(super) fn create_glyph_cursor(
        &mut self,
        i: usize,
        r: &xproto::CreateGlyphCursorRequest,
    ) -> Result {
        self.free_id(i, r.cid)?;
        let font = self.fontable(r.source_font)?;
        let glyph = if font.is_cursor() {
            r.source_char.into()
        } else {
            ARROW
        };
        self.resources
            .insert(r.cid, Resource::Cursor(Rc::new(Shape::System(glyph))));
        Ok(())
    }

    pub(super) fn cursor_changed(&mut self) {
        self.update_cursor();
    }

    /// Whether the pointer is in an area of the screen.
    pub(super) fn pointer_in(&self, area: Rect) -> bool {
        let (x, y) = self.input.root;
        x >= area.x && y >= area.y && x < area.x + area.w && y < area.y + area.h
    }

    /// Moves the pointer to a place of the screen.
    pub(super) fn warp(&mut self, to: (i32, i32)) {
        let to = (
            to.0.clamp(0, self.screen.0 - 1),
            to.1.clamp(0, self.screen.1 - 1),
        );
        if to == self.input.root {
            return;
        }
        self.input.root = to;
        self.pointer_moved_under();
        self.motion();
        server::request(WARP, &[to.0 as u32, to.1 as u32], &[]);
    }

    /// Gives the window of Windows under the pointer the cursor that applies there.
    fn update_cursor(&mut self) {
        let Some(host) = self.input.pointer else {
            return;
        };
        let grabbed = self.input.grab.as_ref().map_or(0, |g| g.cursor);
        let id = if grabbed != 0 {
            grabbed
        } else {
            self.ancestors(self.input.under)
                .iter()
                .find_map(|&w| self.window(w).map(|w| w.cursor).filter(|&c| c != 0))
                .unwrap_or(0)
        };
        self.cursor_shown(id);
        let shape = match self.resources.get(&id) {
            _ if !self.fixes.hidden.is_empty() => Some(self.input.blank.clone()),
            Some(Resource::Cursor(shape)) => Some(shape.clone()),
            _ => None,
        };
        let same = match self.input.cursors.get(&host) {
            Some(Some(old)) => shape.as_ref().is_some_and(|new| Rc::ptr_eq(old, new)),
            Some(None) => shape.is_none(),
            // A new window has the arrow.
            None => shape.is_none(),
        };
        if same {
            return;
        }
        // Width 0: height 0 hides it, height 1 is a cursor of Windows.
        match shape.as_deref() {
            None => {
                server::request(CURSOR, &[host, 0, 1, ARROW, 0], &[]);
            }
            Some(Shape::System(glyph)) => {
                server::request(CURSOR, &[host, 0, 1, *glyph, 0], &[]);
            }
            Some(Shape::Image { w, h, hot, pixels }) => {
                if *w <= MAX_CURSOR && *h <= MAX_CURSOR {
                    let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
                    server::request(CURSOR, &[host, *w, *h, hot.0, hot.1], &bytes);
                }
            }
        }
        self.input.cursors.insert(host, shape);
    }
}

#[cfg(test)]
mod tests {
    use super::transitions;

    #[test]
    fn a_window_manager_keeps_the_focus_its_frame_hands_down() {
        // Root 9, a frame 5 and the program's window 2 inside it, another window 7.
        let (root, frame, client, other) = ([9], [5, 9], [2, 5, 9], [7, 9]);
        // The frame is told the focus stays inside it.
        assert_eq!(transitions(&frame, &client), [(5, false, 2), (2, true, 0)]);
        assert_eq!(transitions(&client, &frame), [(2, false, 0), (5, true, 2)]);
        assert_eq!(
            transitions(&client, &other),
            [(2, false, 3), (5, false, 4), (7, true, 3)]
        );
        assert_eq!(
            transitions(&[], &client),
            [(9, true, 4), (5, true, 4), (2, true, 3)]
        );
        assert_eq!(
            transitions(&client, &root),
            [(2, false, 0), (5, false, 1), (9, true, 2)]
        );
    }
}
