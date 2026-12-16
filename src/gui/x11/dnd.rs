//! XDND, the drag and drop of X. What Windows drops on a window, and what a Wayland program
//! drags over one, reaches the X program under the pointer with the server as the source of the
//! drag. What an X program drags over a Wayland window reaches it through a window of the
//! server's that takes drops, and the Wayland side of the server does the rest.

use super::*;
use crate::gui::drag::Dropped;

/// The newest version of the protocol.
const VERSION: u32 = 5;
/// The server's window under the pointer while an X drag is over a Wayland window.
pub(super) const PROXY: u32 = 0x28;

/// What the drag and drop of the X server says to that of Wayland.
pub enum Bridge {
    /// An X drag came over the server's window, with these types.
    Enter { types: Vec<String>, actions: u32 },
    /// The X program asks for the data of a Wayland drag.
    Read { token: u32, mime: String },
    /// The X target said whether it takes a Wayland drag.
    Status { accepted: bool, action: u32 },
    /// What became of the release of a Wayland drag over an X window.
    Dropped(bool),
    /// The X target is done with the data.
    Finished,
    /// The X source dropped on the server's window (else it left).
    Release { dropped: bool },
    /// The data an X source gave for `token`, if it did.
    Data { token: u32, data: Option<Vec<u8>> },
}

/// What a drag with the server as its source gives.
pub enum Give {
    /// What was dropped from Windows.
    Windows(Dropped),
    /// The types and actions of a Wayland source, which is asked for the data.
    Wayland { types: Vec<String>, actions: u32 },
}

/// A drag to an X program with the server as its source.
pub struct Drag {
    target: u32,
    pub(super) client: usize,
    give: Give,
    /// The place, on the screen.
    place: u32,
    /// Times the program may still say no before a drop of Windows leaves: some first look at
    /// the data.
    patience: u8,
    /// A position was told and not answered; the pointer moved since; the button is up.
    waiting: bool,
    moved: bool,
    release: bool,
    accepted: bool,
    /// Data the program asked for and Wayland did not give yet.
    reads: Vec<Read>,
}

#[derive(Clone, Copy)]
struct Read {
    token: u32,
    requestor: u32,
    selection: u32,
    target: u32,
    property: u32,
    time: u32,
}

/// An X drag over the server's window.
struct Over {
    source: u32,
    /// The types the source listed, by name.
    listed: Vec<String>,
    /// A position is not answered: the Wayland target did not say yet.
    owed: bool,
    answer: Option<(bool, u32)>,
}

#[derive(Default)]
pub struct State {
    pub(super) drag: Option<Drag>,
    /// An X program is dragging: it took `XdndSelection` and the button is not up yet.
    pub(super) source: bool,
    over: Option<Over>,
    pub(super) out: Vec<Bridge>,
    token: u32,
}

/// The bits of `wl_data_device_manager` actions.
const COPY: u32 = 1;
const MOVE: u32 = 2;
const ASK: u32 = 4;

/// The type of `types` that answers for the X target `name`.
fn mime_of(name: &str, types: &[String]) -> Option<String> {
    let has = |t: &str| types.iter().any(|x| x == t);
    if has(name) {
        return Some(name.into());
    }
    match name {
        "UTF8_STRING" | "TEXT" | "STRING" => ["text/plain;charset=utf-8", "text/plain"]
            .into_iter()
            .find(|t| has(t))
            .map(Into::into),
        _ => None,
    }
}

impl X11 {
    fn action_atom(&mut self, action: u32) -> u32 {
        let name = match action {
            MOVE => "XdndActionMove",
            ASK => "XdndActionAsk",
            0 => return 0,
            _ => "XdndActionCopy",
        };
        self.intern(name)
    }

    fn action_of(&self, atom: u32) -> u32 {
        match self.atom_name(atom) {
            Some("XdndActionMove") => MOVE,
            Some("XdndActionAsk") => ASK,
            _ => COPY,
        }
    }

    /// The first window under a place of the screen, from `window` down, that says it takes
    /// drops, its client and version.
    fn drop_target(&mut self, window: u32, at: (i32, i32)) -> Option<(u32, usize, u32)> {
        let aware = self.intern("XdndAware");
        let mut target = window;
        for _ in 0..64 {
            let version = self
                .window(target)
                .and_then(|w| w.properties.get(&aware))
                .and_then(|p| p.data.first().copied());
            if let Some(version) = version {
                let client = ((target >> ID_SHIFT) as usize).checked_sub(1)?;
                return Some((target, client, u32::from(version).min(VERSION)));
            }
            let (ox, oy) = self.origin(target);
            target = self.child_at(target, at.0 - ox, at.1 - oy);
            if target == 0 {
                break;
            }
        }
        None
    }

    /// Enters `target` with what the drag gives, and says where the pointer is.
    fn enter(&mut self, target: (u32, usize, u32), place: u32, give: Give) {
        let (names, more): (Vec<String>, bool) = match &give {
            Give::Windows(d) => (d.types().iter().map(|&t| t.into()).collect(), false),
            Give::Wayland { types, .. } => {
                let mut names = types.clone();
                if mime_of("UTF8_STRING", types).is_some()
                    && !types.iter().any(|t| t == "UTF8_STRING")
                {
                    names.insert(0, "UTF8_STRING".into());
                }
                let more = names.len() > 3;
                (names, more)
            }
        };
        if names.is_empty() {
            return;
        }
        let atoms: Vec<u32> = names.iter().map(|t| self.intern(t)).collect();
        if more {
            let property = self.intern("XdndTypeList");
            let kind = self.intern("ATOM");
            let data: Vec<u8> = atoms.iter().flat_map(|a| a.to_le_bytes()).collect();
            let _ = self.change_property(CLIP_WINDOW, property, kind, 32, 0, &data);
        }
        let atom = |k: usize| atoms.get(k).copied().unwrap_or(0);
        self.dnd.drag = Some(Drag {
            target: target.0,
            client: target.1,
            give,
            place,
            patience: 3,
            waiting: false,
            moved: false,
            release: false,
            accepted: false,
            reads: Vec::new(),
        });
        self.tell_target(
            "XdndEnter",
            [
                CLIP_WINDOW,
                target.2 << 24 | u32::from(more),
                atom(0),
                atom(1),
                atom(2),
            ],
        );
        self.position();
    }

    /// Drops on the window of Windows `host`, at a place of it.
    pub fn drop_at(&mut self, host: u32, x: i32, y: i32, data: Dropped) {
        let Some(window) = self.hosted(host) else {
            return;
        };
        let origin = self.origin(window);
        let at = (origin.0 + x, origin.1 + y);
        if let Some(target) = self.drop_target(window, at) {
            self.enter(target, place(at), Give::Windows(data));
        }
    }

    /// A Wayland drag is at a place of the window of Windows `host`.
    pub fn bridge_over(&mut self, host: u32, x: i32, y: i32, types: &[String], actions: u32) {
        let Some(window) = self.hosted(host) else {
            return;
        };
        let origin = self.origin(window);
        let at = (origin.0 + x, origin.1 + y);
        let target = self.drop_target(window, at);
        let same = self.dnd.drag.as_ref().is_some_and(|d| {
            matches!(d.give, Give::Wayland { .. })
                && !d.release
                && Some(d.target) == target.map(|t| t.0)
        });
        if same {
            if let Some(d) = &mut self.dnd.drag {
                d.place = place(at);
                d.moved = true;
                if !d.waiting {
                    self.position();
                }
            }
            return;
        }
        self.bridge_leave();
        if let Some(target) = target {
            let give = Give::Wayland {
                types: types.to_vec(),
                actions,
            };
            self.enter(target, place(at), give);
        }
    }

    /// The Wayland drag left the X window.
    pub fn bridge_leave(&mut self) {
        if self
            .dnd
            .drag
            .as_ref()
            .is_some_and(|d| matches!(d.give, Give::Wayland { .. }))
        {
            self.tell_target("XdndLeave", [CLIP_WINDOW, 0, 0, 0, 0]);
            self.dnd.drag = None;
            self.dnd.out.push(Bridge::Status {
                accepted: false,
                action: 0,
            });
        }
    }

    /// The button of a Wayland drag is up over an X window: `Bridge::Dropped` says what became
    /// of it, at once or when the program answers.
    pub fn bridge_release(&mut self) {
        let waiting = match &mut self.dnd.drag {
            Some(d) if matches!(d.give, Give::Wayland { .. }) => {
                d.release = true;
                d.waiting
            }
            _ => {
                self.dnd.out.push(Bridge::Dropped(false));
                return;
            }
        };
        if !waiting {
            self.released();
        }
    }

    fn released(&mut self) {
        let accepted = self.dnd.drag.as_ref().is_some_and(|d| d.accepted);
        if accepted {
            let time = self.now();
            self.tell_target("XdndDrop", [CLIP_WINDOW, 0, time, 0, 0]);
        } else {
            self.tell_target("XdndLeave", [CLIP_WINDOW, 0, 0, 0, 0]);
            self.dnd.drag = None;
        }
        self.dnd.out.push(Bridge::Dropped(accepted));
    }

    /// The data a Wayland source gave to what the X program asked for.
    pub fn bridge_data(&mut self, token: u32, data: &[u8]) {
        let Some(drag) = &mut self.dnd.drag else {
            return;
        };
        let Some(k) = drag.reads.iter().position(|r| r.token == token) else {
            return;
        };
        let r = drag.reads.remove(k);
        let client = drag.client;
        let given = self
            .change_property(r.requestor, r.property, r.target, 8, 0, data)
            .is_ok();
        self.selection_notify(
            client,
            r.requestor,
            r.selection,
            r.target,
            if given { r.property } else { 0 },
            r.time,
        );
    }

    fn position(&mut self) {
        let Some(drag) = &mut self.dnd.drag else {
            return;
        };
        drag.waiting = true;
        drag.moved = false;
        let place = drag.place;
        // Copy, unless the source can only do something else.
        let action = match &drag.give {
            Give::Wayland { actions, .. } if actions & COPY == 0 && actions & MOVE != 0 => MOVE,
            _ => COPY,
        };
        let time = self.now();
        let action = self.action_atom(action);
        self.tell_target("XdndPosition", [CLIP_WINDOW, 0, place, time, action]);
    }

    fn tell_target(&mut self, kind: &str, data: [u32; 5]) {
        let Some(drag) = &self.dnd.drag else {
            return;
        };
        let (client, window) = (drag.client, drag.target);
        self.client_message(client, window, kind, data);
    }

    fn client_message(&mut self, client: usize, window: u32, kind: &str, data: [u32; 5]) {
        let kind = self.intern(kind);
        let event = xproto::ClientMessageEvent {
            response_type: xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window,
            type_: kind,
            data: data.into(),
        };
        self.event(client, event.into());
    }

    /// A message of a program to the server's window.
    pub(super) fn drag_answer(&mut self, event: &[u8; 32]) {
        let word = |at: usize| {
            u32::from_le_bytes([event[at], event[at + 1], event[at + 2], event[at + 3]])
        };
        let (kind, flags, action) = (word(8), word(16), word(28));
        let name = self.atom_name(kind).map(str::to_string);
        match name.as_deref() {
            Some("XdndStatus") => self.status(flags & 1 != 0, action),
            Some("XdndFinished") => {
                if let Some(d) = self.dnd.drag.take()
                    && matches!(d.give, Give::Wayland { .. })
                {
                    self.dnd.out.push(Bridge::Finished);
                }
            }
            _ => {}
        }
    }

    fn status(&mut self, accepted: bool, action: u32) {
        let action = self.action_of(action);
        let time = self.now();
        let Some(d) = &mut self.dnd.drag else {
            return;
        };
        d.waiting = false;
        d.accepted = accepted;
        if let Give::Wayland { .. } = d.give {
            let (moved, release) = (d.moved, d.release);
            self.dnd.out.push(Bridge::Status {
                accepted,
                action: if accepted { action } else { 0 },
            });
            if release {
                self.released();
            } else if moved {
                self.position();
            }
        } else if accepted {
            self.tell_target("XdndDrop", [CLIP_WINDOW, 0, time, 0, 0]);
        } else if d.patience > 0 {
            d.patience -= 1;
            self.position();
        } else {
            self.tell_target("XdndLeave", [CLIP_WINDOW, 0, 0, 0, 0]);
            self.dnd.drag = None;
        }
    }

    /// Answers a program that asks for the data of a drag whose source is the server. Whether
    /// the answer comes later.
    pub(super) fn give_drop(
        &mut self,
        requestor: u32,
        selection: u32,
        target: u32,
        property: u32,
        time: u32,
    ) -> (bool, bool) {
        let Some(name) = self.atom_name(target).map(str::to_string) else {
            return (false, false);
        };
        let Some(drag) = &self.dnd.drag else {
            return (false, false);
        };
        if name == "TARGETS" {
            let types: Vec<String> = match &drag.give {
                Give::Windows(d) => d.types().iter().map(|&t| t.into()).collect(),
                Give::Wayland { types, .. } => {
                    let mut names = types.clone();
                    if mime_of("UTF8_STRING", types).is_some() {
                        names.push("UTF8_STRING".into());
                    }
                    names
                }
            };
            let data: Vec<u8> = types
                .iter()
                .flat_map(|t| self.intern(t).to_le_bytes())
                .collect();
            let kind = self.intern("ATOM");
            let given = self
                .change_property(requestor, property, kind, 32, 0, &data)
                .is_ok();
            return (given, false);
        }
        match &drag.give {
            Give::Windows(d) => {
                let Some(data) = d.get(&name).map(<[u8]>::to_vec) else {
                    return (false, false);
                };
                let given = self
                    .change_property(requestor, property, target, 8, 0, &data)
                    .is_ok();
                (given, false)
            }
            Give::Wayland { types, .. } => {
                let Some(mime) = mime_of(&name, types) else {
                    return (false, false);
                };
                self.dnd.token += 1;
                let token = self.dnd.token;
                if let Some(d) = &mut self.dnd.drag {
                    d.reads.push(Read {
                        token,
                        requestor,
                        selection,
                        target,
                        property,
                        time,
                    });
                }
                self.dnd.out.push(Bridge::Read { token, mime });
                (false, true)
            }
        }
    }

    // ───────────── an X drag over a Wayland window ─────────────

    /// Whether an X program is dragging.
    pub fn dragging(&self) -> bool {
        self.dnd.source
    }

    /// Takes what there is to tell the Wayland side.
    pub fn take_bridge(&mut self) -> Vec<Bridge> {
        std::mem::take(&mut self.dnd.out)
    }

    /// The pointer of an X drag is over a Wayland window: the server's window comes under it.
    pub fn proxy_motion(&mut self, x: i32, y: i32) {
        if self.window(PROXY).is_none() {
            let (w, h) = self.screen;
            let Some(mut proxy) = Win::new(ROOT, 24, w, h, true) else {
                return;
            };
            proxy.override_redirect = true;
            self.resources
                .insert(PROXY, Resource::Window(Box::new(proxy)));
            if let Some(root) = self.window_mut(ROOT) {
                root.children.push(PROXY);
            }
            let aware = self.intern("XdndAware");
            let kind = self.intern("ATOM");
            let _ = self.change_property(PROXY, aware, kind, 32, 0, &VERSION.to_le_bytes());
            let event = xproto::CreateNotifyEvent {
                response_type: xproto::CREATE_NOTIFY_EVENT,
                sequence: 0,
                parent: ROOT,
                window: PROXY,
                x: 0,
                y: 0,
                width: w as u16,
                height: h as u16,
                border_width: 0,
                override_redirect: true,
            };
            self.deliver(ROOT, requests::SUBSTRUCTURE_NOTIFY, event.into());
        }
        if !self.proxied() {
            // Over the windows made since it last was.
            if let Some(root) = self.window_mut(ROOT) {
                root.children.retain(|&c| c != PROXY);
                root.children.push(PROXY);
            }
            self.map(PROXY);
        }
        self.pointer_to_proxy(x, y);
    }

    /// The pointer of an X drag left the Wayland windows. The window stays, as the program may
    /// still say to it that the drag left.
    pub fn proxy_leave(&mut self) {
        if self.proxied() {
            self.unmap(PROXY);
            self.pointer_moved_under();
        }
    }

    /// Whether the server's window is under the pointer.
    pub(super) fn proxied(&self) -> bool {
        self.window(PROXY).is_some_and(|w| w.mapped)
    }

    /// The program that was dragging ended, or its window did.
    pub(super) fn source_gone(&mut self) {
        if std::mem::take(&mut self.dnd.source) {
            self.proxy_leave();
            if self.dnd.over.take().is_some() {
                self.dnd.out.push(Bridge::Release { dropped: false });
            }
        }
    }

    /// A message of an X drag to the server's window.
    pub(super) fn proxy_message(&mut self, event: &[u8; 32]) {
        let word = |at: usize| {
            u32::from_le_bytes([event[at], event[at + 1], event[at + 2], event[at + 3]])
        };
        let (kind, source, flags) = (word(8), word(12), word(16));
        match self.atom_name(kind).map(str::to_string).as_deref() {
            Some("XdndEnter") => {
                let atoms: Vec<u32> = if flags & 1 != 0 {
                    let property = self.intern("XdndTypeList");
                    self.window(source)
                        .and_then(|w| w.properties.get(&property))
                        .map_or_else(Vec::new, |p| words(&p.data))
                } else {
                    vec![word(20), word(24), word(28)]
                };
                let mut types: Vec<String> = atoms
                    .iter()
                    .filter_map(|&a| self.atom_name(a).map(str::to_string))
                    .collect();
                let listed = types.clone();
                if types.iter().any(|t| t == "UTF8_STRING")
                    && !types.iter().any(|t| t.starts_with("text/plain;"))
                {
                    types.push("text/plain;charset=utf-8".into());
                }
                let list = self.intern("XdndActionList");
                let actions = self
                    .window(source)
                    .and_then(|w| w.properties.get(&list))
                    .map(|p| words(&p.data))
                    .unwrap_or_default()
                    .iter()
                    .fold(COPY, |all, &a| all | self.action_of(a));
                self.dnd.over = Some(Over {
                    source,
                    listed,
                    owed: false,
                    answer: None,
                });
                self.dnd.out.push(Bridge::Enter { types, actions });
            }
            Some("XdndPosition") => {
                if let Some(over) = &mut self.dnd.over {
                    over.owed = true;
                }
                self.send_status();
            }
            Some("XdndLeave") => {
                self.dnd.over = None;
                self.dnd.out.push(Bridge::Release { dropped: false });
            }
            Some("XdndDrop") => self.dnd.out.push(Bridge::Release { dropped: true }),
            _ => {}
        }
    }

    /// Tells the X source what the Wayland target says, if a position waits for it.
    fn send_status(&mut self) {
        let Some(over) = &mut self.dnd.over else {
            return;
        };
        let Some((accepted, action)) = over.answer.filter(|_| over.owed) else {
            return;
        };
        over.owed = false;
        let source = over.source;
        let action = self.action_atom(action);
        if let Some(client) = self.client_of(source) {
            let data = [PROXY, u32::from(accepted) | 2, 0, 0, action];
            self.client_message(client, source, "XdndStatus", data);
        }
    }

    /// Whether the X source of the drag over the server's window listed this type.
    pub(super) fn source_lists(&self, mime: &str) -> bool {
        self.dnd
            .over
            .as_ref()
            .is_some_and(|o| o.listed.iter().any(|t| t == mime))
    }

    /// What the Wayland target says about an X drag.
    pub fn source_status(&mut self, accepted: bool, action: u32) {
        let Some(over) = &mut self.dnd.over else {
            return;
        };
        let answer = Some((accepted, action));
        if over.answer != answer {
            over.answer = answer;
            over.owed = true;
            self.send_status();
        }
    }

    /// The Wayland target is done with an X drag.
    pub fn source_finished(&mut self, accepted: bool, action: u32) {
        let Some(over) = self.dnd.over.take() else {
            return;
        };
        let action = self.action_atom(action);
        if let Some(client) = self.client_of(over.source) {
            let data = [PROXY, u32::from(accepted), action, 0, 0];
            self.client_message(client, over.source, "XdndFinished", data);
        }
    }
}

/// A place of the screen as XDND writes it.
fn place(at: (i32, i32)) -> u32 {
    (at.0 as u32) << 16 | (at.1 as u32 & 0xffff)
}

/// The words of a property of format 32.
fn words(data: &[u8]) -> Vec<u32> {
    data.as_chunks::<4>()
        .0
        .iter()
        .map(|&b| u32::from_le_bytes(b))
        .collect()
}
