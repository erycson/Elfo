//! Drag and drop between programs: of Wayland (`wl_data_device.start_drag`), of X (XDND) and
//! from one to the other. While the button is held the pointer belongs to the drag, and the
//! window server names the window under it.

use super::super::drag::URI_TYPE;
use super::super::x11::dnd::Bridge;
use super::*;

/// The actions of `wl_data_device_manager`.
const COPY: u32 = 1;
const MOVE: u32 = 2;

/// What a `wl_data_source` offers.
#[derive(Default)]
pub struct Source {
    pub types: Vec<String>,
    pub actions: u32,
    pub version: u32,
}

/// Who drags.
#[derive(Clone)]
enum Origin {
    /// A Wayland client and its `wl_data_source`: 0 keeps the drag inside the client.
    Wayland { client: usize, source: u32 },
    /// An X program, whose types and actions the X server told.
    X { types: Vec<String>, actions: u32 },
}

/// What is under the pointer.
enum Focus {
    /// A surface of a client, and the offers made to it.
    Surface {
        window: u32,
        client: usize,
        offers: Vec<u32>,
    },
    /// A window of an X program, which the X server speaks to.
    X,
}

/// A drag under way.
pub struct Drag {
    origin: Origin,
    icon: u32,
    focus: Option<Focus>,
    accepted: bool,
    action: u32,
    /// The button is up over an X window, which did not answer yet.
    releasing: bool,
    /// The Wayland target of an X drag said something the X server must hear.
    answered: bool,
}

/// The source of the last drag, which its offers may still read.
#[derive(Clone, Copy)]
pub enum Dragged {
    Wayland { client: usize, source: u32 },
    X { action: u32 },
}

impl Server {
    pub(super) fn start_drag(&mut self, i: usize, source: u32, icon: u32) {
        // A drag that waits for an answer that never came does not hold the next one.
        if self
            .drag
            .as_ref()
            .is_some_and(|d| !d.releasing && matches!(d.origin, Origin::Wayland { .. }))
        {
            return;
        }
        let serial = self.next_serial();
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        if let Some(s) = c.surface(icon) {
            s.role = Role::Cursor;
        }
        // The pointer leaves the window where the drag begins.
        let window = c.pointer_window;
        let surface = self
            .windows
            .get(&window)
            .filter(|w| w.client == i)
            .map(|w| w.surface);
        if let Some(surface) = surface {
            for p in c.of_kind(|o| matches!(o, Object::Pointer(_))) {
                drop(c.event(p, 1).u32(serial).u32(surface));
            }
        }
        c.pointer_window = 0;
        self.drag = Some(Drag {
            origin: Origin::Wayland { client: i, source },
            icon,
            focus: None,
            accepted: false,
            action: 0,
            releasing: false,
            answered: false,
        });
        request(DRAG, &[1], &[]);
    }

    /// The events of the pointer while a Wayland drag is under way. Whether this was one of
    /// them.
    pub(super) fn drag_event(&mut self, kind: u32, window: u32, a: i32, b: i32) -> bool {
        let Some(releasing) = self
            .drag
            .as_ref()
            .filter(|d| matches!(d.origin, Origin::Wayland { .. }))
            .map(|d| d.releasing)
        else {
            return false;
        };
        // After the release the pointer is the windows' again.
        if releasing {
            return false;
        }
        match kind {
            E_ENTER | E_MOTION => self.drag_over(window, a, b),
            E_LEAVE => self.drag_leave(),
            E_BUTTON if b == 0 => self.drag_end(),
            E_BUTTON | E_AXIS => {}
            _ => return false,
        }
        true
    }

    /// The events of the pointer while an X program drags: over a Wayland window the server
    /// stands for it, on both sides. Whether this was one of them.
    pub(super) fn x_drag_event(
        &mut self,
        kind: u32,
        window: u32,
        a: i32,
        b: i32,
        screen: u32,
    ) -> bool {
        if !matches!(kind, E_ENTER | E_LEAVE | E_MOTION | E_BUTTON | E_AXIS) {
            return false;
        }
        let Some(x) = self.x11.as_mut().filter(|x| x.dragging()) else {
            return false;
        };
        if window >= x11::HOST_IDS {
            x.proxy_leave();
            self.drag_leave_x_source();
            return false;
        }
        match kind {
            E_ENTER | E_MOTION => {
                // The place on the screen, for what the program moves with the pointer.
                let at = match screen {
                    0 => (a, b),
                    s => (
                        i32::from(s as u16 as i16),
                        i32::from((s >> 16) as u16 as i16),
                    ),
                };
                self.pointed = (window, a, b);
                x.proxy_motion(at.0, at.1);
                if self.x_drags() {
                    self.drag_over(window, a, b);
                }
            }
            E_LEAVE => self.drag_leave_x_source(),
            E_BUTTON if b == 0 => x.proxy_release(),
            _ => {}
        }
        true
    }

    fn x_drags(&self) -> bool {
        self.drag
            .as_ref()
            .is_some_and(|d| matches!(d.origin, Origin::X { .. }))
    }

    fn drag_leave_x_source(&mut self) {
        if self.x_drags() {
            self.drag_leave();
        }
    }

    /// The types and actions of the source, and its version of `wl_data_source`.
    fn drag_source(&self) -> Option<(Vec<String>, u32, u32)> {
        match &self.drag.as_ref()?.origin {
            &Origin::Wayland { client, source } => {
                match self.clients[client].as_ref()?.objects.get(&source) {
                    Some(Object::DataSource(s)) => Some((s.types.clone(), s.actions, s.version)),
                    _ => None,
                }
            }
            Origin::X { types, actions } => Some((types.clone(), *actions, 0)),
        }
    }

    /// An event to the Wayland source of the drag, from a version of it on.
    fn tell_source(&mut self, from: u32, event: impl FnOnce(&mut Client, u32)) {
        let Some(Origin::Wayland { client, source }) = self.drag.as_ref().map(|d| &d.origin) else {
            return;
        };
        let source = *source;
        if let Some(c) = self.clients[*client].as_mut()
            && matches!(c.objects.get(&source), Some(Object::DataSource(s)) if s.version >= from)
        {
            event(c, source);
        }
    }

    fn drag_over(&mut self, window: u32, x: i32, y: i32) {
        let Some(drag) = &self.drag else {
            return;
        };
        let (from, inside) = match drag.origin {
            Origin::Wayland { client, source } => (Some(client), source == 0),
            Origin::X { .. } => (None, false),
        };
        if window >= x11::HOST_IDS {
            if inside || from.is_none() {
                return;
            }
            if !matches!(drag.focus, Some(Focus::X)) {
                self.drag_leave();
            }
            let offered = self.drag_source();
            if let (Some((types, actions, _)), Some(x11)) = (offered, &mut self.x11) {
                x11.bridge_over(window, x, y, &types, actions);
                if let Some(d) = &mut self.drag {
                    d.focus = Some(Focus::X);
                }
                self.show_icon(window);
            }
            return;
        }
        let found = self.windows.get(&window).map(|w| (w.client, w.surface));
        let Some((j, surface)) = found else {
            self.drag_leave();
            return;
        };
        let time = self.now();
        let origin = self.clients[j]
            .as_mut()
            .and_then(|c| c.surface(surface))
            .and_then(|s| s.geometry)
            .map_or((0, 0), |g| (g.x, g.y));
        let at = (x + origin.0, y + origin.1);
        let there = matches!(
            self.drag.as_ref().and_then(|d| d.focus.as_ref()),
            Some(Focus::Surface { window: w, .. }) if *w == window
        );
        if !there {
            self.drag_leave();
            // Without a source the drag is the client's own affair.
            if inside && Some(j) != from {
                return;
            }
            let offered = self.drag_source();
            let serial = self.next_serial();
            let Some(c) = self.clients[j].as_mut() else {
                return;
            };
            let devices: Vec<(u32, u32)> = c
                .objects
                .iter()
                .filter_map(|(&id, o)| match o {
                    &Object::DataDevice(version) => Some((id, version)),
                    _ => None,
                })
                .collect();
            let mut offers = Vec::new();
            for (device, version) in devices {
                let mut id = 0;
                if let Some((types, actions, _)) = &offered {
                    id = c.next_id;
                    c.next_id += 1;
                    let offer = Offer::Drag { version };
                    c.objects.insert(id, Object::DataOffer(offer));
                    drop(c.event(device, 0).u32(id));
                    for t in types {
                        drop(c.event(id, 0).string(t));
                    }
                    if version >= 3 {
                        drop(c.event(id, 1).u32(*actions));
                    }
                    offers.push(id);
                }
                drop(
                    c.event(device, 1)
                        .u32(serial)
                        .u32(surface)
                        .fixed(at.0)
                        .fixed(at.1)
                        .u32(id),
                );
            }
            if let Some(drag) = &mut self.drag {
                drag.focus = Some(Focus::Surface {
                    window,
                    client: j,
                    offers,
                });
            }
            self.show_icon(window);
        }
        if let Some(c) = self.clients[j].as_mut() {
            for device in c.of_kind(|o| matches!(o, Object::DataDevice(_))) {
                drop(c.event(device, 3).u32(time).fixed(at.0).fixed(at.1));
            }
        }
    }

    fn drag_leave(&mut self) {
        let Some(focus) = self.drag.as_mut().and_then(|d| d.focus.take()) else {
            return;
        };
        if let Some(drag) = &mut self.drag {
            drag.accepted = false;
            drag.action = 0;
        }
        match focus {
            Focus::Surface { client, .. } => {
                if let Some(c) = self.clients[client].as_mut() {
                    for device in c.of_kind(|o| matches!(o, Object::DataDevice(_))) {
                        drop(c.event(device, 2));
                    }
                }
            }
            Focus::X => {
                if let Some(x) = &mut self.x11 {
                    x.bridge_leave();
                }
            }
        }
        // target: nothing is accepted.
        self.tell_source(0, |c, source| drop(c.event(source, 0).u32(0)));
    }

    /// The button was released: the drop, or nothing.
    fn drag_end(&mut self) {
        let Some(d) = &mut self.drag else {
            return;
        };
        let taken = match &d.focus {
            None => false,
            // The X server says when the program answers.
            Some(Focus::X) => {
                d.releasing = true;
                if let Some(x) = &mut self.x11 {
                    x.bridge_release();
                }
                return;
            }
            Some(Focus::Surface { client, offers, .. }) => {
                // From version 3 on an action must have been agreed on too.
                let newer = offers.iter().any(|id| {
                    matches!(
                        self.clients[*client]
                            .as_ref()
                            .and_then(|c| c.objects.get(id)),
                        Some(Object::DataOffer(Offer::Drag { version: 3.. }))
                    )
                });
                matches!(d.origin, Origin::Wayland { source: 0, .. })
                    || (d.accepted && (!newer || d.action != 0))
            }
        };
        if taken {
            self.drop_on_focus();
        } else {
            self.drag_leave();
        }
        self.drag_done(taken);
    }

    /// Tells the surface under the pointer of the drop.
    fn drop_on_focus(&mut self) {
        if let Some(Focus::Surface { client, .. }) =
            self.drag.as_ref().and_then(|d| d.focus.as_ref())
            && let Some(c) = self.clients[*client].as_mut()
        {
            for device in c.of_kind(|o| matches!(o, Object::DataDevice(_))) {
                drop(c.event(device, 4));
                drop(c.event(device, 2));
            }
        }
    }

    /// Ends the drag: the source hears what became of it, and stays known to the offers,
    /// which may still be read.
    fn drag_done(&mut self, taken: bool) {
        if taken {
            // dnd_drop_performed
            self.tell_source(3, |c, source| drop(c.event(source, 3)));
        } else {
            // cancelled
            self.tell_source(0, |c, source| drop(c.event(source, 2)));
        }
        self.dragged = self.drag.take().map(|d| match d.origin {
            Origin::Wayland { client, source } => Dragged::Wayland { client, source },
            Origin::X { .. } => Dragged::X { action: d.action },
        });
        request(DRAG, &[0], &[]);
    }

    /// The drag left every window: a Wayland source is asked for its files or text, an X one by
    /// the X server.
    pub(super) fn drag_out(&mut self) {
        let origin = self.drag.as_ref().map(|d| d.origin.clone());
        let Some(Origin::Wayland { client, source }) = origin else {
            self.drag_leave_x_source();
            if let Some(x) = &mut self.x11 {
                x.proxy_leave();
                x.drag_out();
            }
            return;
        };
        let Some((types, ..)) = self.drag_source() else {
            return;
        };
        let wanted = [URI_TYPE, "text/plain;charset=utf-8", "text/plain"];
        let Some(kind) = wanted.iter().find(|&&w| types.iter().any(|t| t == w)) else {
            return;
        };
        self.read_source(client, source, kind, Incoming::EXPORT);
    }

    /// Asks a Wayland source for a type, to be read by the server.
    fn read_source(&mut self, client: usize, source: u32, mime: &str, purpose: u8) -> Option<()> {
        let (read, write) = files::create_pipe(O_CLOEXEC).ok()?;
        files::setfl(read, O_NONBLOCK);
        let Some(c) = self.clients[client]
            .as_mut()
            .filter(|c| matches!(c.objects.get(&source), Some(Object::DataSource(_))))
        else {
            files::close(read);
            files::close(write);
            return None;
        };
        drop(c.event(source, 1).string(mime));
        c.out_fds.push(write);
        self.incoming.push(Incoming {
            client,
            fd: read,
            image: false,
            purpose,
            token: 0,
            data: Vec::new(),
        });
        self.flush(client);
        Some(())
    }

    /// The Wayland source of the drag, or of the last one.
    fn wayland_source(&self) -> Option<(usize, u32)> {
        match (self.drag.as_ref().map(|d| &d.origin), self.dragged) {
            (Some(&Origin::Wayland { client, source }), _)
            | (None, Some(Dragged::Wayland { client, source })) => Some((client, source)),
            _ => None,
        }
    }

    /// What the drag and drop of the X server has to say.
    pub(super) fn bridge(&mut self) {
        loop {
            let said = match &mut self.x11 {
                Some(x) => x.take_bridge(),
                None => return,
            };
            if said.is_empty() {
                break;
            }
            for what in said {
                self.bridged(what);
            }
        }
        // Once for all a client said, as accepting comes in two requests.
        let answer = self
            .drag
            .as_mut()
            .and_then(|d| std::mem::take(&mut d.answered).then_some(d))
            .map(|d| (d.accepted, d.action));
        if let (Some((accepted, action)), Some(x)) = (answer, &mut self.x11) {
            x.source_status(accepted && action != 0, action);
        }
    }

    fn bridged(&mut self, what: Bridge) {
        match what {
            Bridge::Enter { types, actions } => {
                self.drag_leave_x_source();
                self.drag = Some(Drag {
                    origin: Origin::X { types, actions },
                    icon: 0,
                    focus: None,
                    accepted: false,
                    action: 0,
                    releasing: false,
                    answered: false,
                });
                let (window, x, y) = self.pointed;
                self.drag_over(window, x, y);
            }
            Bridge::Release { dropped } => {
                if !self.x_drags() {
                    return;
                }
                if let Some(x) = &mut self.x11 {
                    x.proxy_leave();
                }
                if dropped {
                    self.drop_on_focus();
                    self.drag_done(true);
                } else {
                    self.drag_leave();
                    self.drag = None;
                }
            }
            Bridge::Data { token, data } => {
                if let Some(fd) = self.x_reads.remove(&token) {
                    match data {
                        Some(data) => self.send(fd, data),
                        None => {
                            files::close(fd);
                        }
                    }
                }
            }
            Bridge::Status { accepted, action } => {
                let Some(d) = &mut self.drag else {
                    return;
                };
                if !matches!(d.origin, Origin::Wayland { .. }) {
                    return;
                }
                let changed = (d.accepted, d.action) != (accepted, action);
                (d.accepted, d.action) = (accepted, action);
                if changed {
                    let kind = self.drag_source().and_then(|s| s.0.into_iter().next());
                    self.tell_source(0, |c, source| {
                        let event = c.event(source, 0);
                        match kind.filter(|_| accepted) {
                            Some(kind) => drop(event.string(&kind)),
                            None => drop(event.u32(0)),
                        }
                    });
                    self.tell_source(3, |c, source| drop(c.event(source, 5).u32(action)));
                }
            }
            Bridge::Dropped(taken) => {
                if self.drag.as_ref().is_some_and(|d| d.releasing) {
                    self.drag_done(taken);
                }
            }
            Bridge::Read { token, mime } => {
                let asked = self.wayland_source().and_then(|(client, source)| {
                    self.read_source(client, source, &mime, Incoming::BRIDGE)
                });
                match (asked, self.incoming.last_mut()) {
                    (Some(()), Some(t)) => t.token = token,
                    _ => {
                        if let Some(x) = &mut self.x11 {
                            x.bridge_data(token, &[]);
                        }
                    }
                }
            }
            Bridge::Finished => {
                if let Some(Dragged::Wayland { client, source }) = self.dragged.take()
                    && let Some(c) = self.clients[client].as_mut()
                    && matches!(c.objects.get(&source), Some(Object::DataSource(s)) if s.version >= 3)
                {
                    drop(c.event(source, 4));
                }
            }
        }
    }

    /// A client that ends takes its drag with it.
    pub(super) fn forget_drags(&mut self, i: usize) {
        if matches!(self.dragged, Some(Dragged::Wayland { client, .. }) if client == i) {
            self.dragged = None;
        }
        if let Some(d) = &mut self.drag {
            if matches!(d.focus, Some(Focus::Surface { client, .. }) if client == i) {
                d.focus = None;
            }
            if matches!(d.origin, Origin::Wayland { client, .. } if client == i) {
                self.drag_leave();
                self.drag = None;
                request(DRAG, &[0], &[]);
            }
        }
    }

    /// The icon of the drag is the cursor over the window.
    pub(super) fn show_icon(&mut self, window: u32) {
        let Some(&Drag {
            origin: Origin::Wayland { client, .. },
            icon,
            ..
        }) = self.drag.as_ref()
        else {
            return;
        };
        if let Some(c) = self.clients[client].as_mut()
            && let Some(s) = c.surface(icon)
        {
            let (w, h) = s.size;
            if w > 0 && s.copy.len() == w as usize * h as usize * 4 {
                request(CURSOR, &[window, w, h, 0, 0], &s.copy);
            }
        }
    }

    /// The requests of an offer of a drag.
    pub(super) fn drag_offer(&mut self, i: usize, id: u32, op: u16, a: &mut Args, version: u32) {
        match op {
            // accept
            0 => {
                let _serial = a.u32();
                let kind = a.string().to_string();
                if let Some(d) = &mut self.drag {
                    d.accepted = !kind.is_empty();
                    // Before version 3 there is no action to agree on.
                    if version < 3 {
                        d.action = if d.accepted { COPY } else { 0 };
                    }
                    d.answered = version < 3 || !d.accepted || d.action != 0;
                }
                self.tell_source(0, |c, source| {
                    let event = c.event(source, 0);
                    match kind.is_empty() {
                        true => drop(event.u32(0)),
                        false => drop(event.string(&kind)),
                    }
                });
            }
            // receive: the source writes to the descriptor of the target.
            1 => {
                let kind = a.string().to_string();
                let Some(fd) = self.clients[i].as_mut().and_then(|c| c.fds.pop_front()) else {
                    return;
                };
                if let Some((j, source)) = self.wayland_source() {
                    match self.clients[j].as_mut() {
                        Some(c)
                            if matches!(c.objects.get(&source), Some(Object::DataSource(_))) =>
                        {
                            drop(c.event(source, 1).string(&kind));
                            c.out_fds.push(fd);
                            self.flush(j);
                        }
                        _ => {
                            files::close(fd);
                        }
                    }
                } else if let Some(x) = &mut self.x11 {
                    self.x_token += 1;
                    self.x_reads.insert(self.x_token, fd);
                    x.source_read(self.x_token, kind);
                } else {
                    files::close(fd);
                }
            }
            // destroy: before version 3 it is also the end of what was dropped.
            2 => {
                if version < 3
                    && let Some(Dragged::X { action }) = self.dragged
                {
                    self.dragged = None;
                    if let Some(x) = &mut self.x11 {
                        x.source_finished(true, action);
                    }
                }
                if let Some(c) = self.clients[i].as_mut() {
                    c.delete(id);
                }
            }
            // finish
            3 => match self.dragged.take() {
                Some(Dragged::Wayland { client, source }) => {
                    if let Some(c) = self.clients[client].as_mut()
                        && matches!(c.objects.get(&source), Some(Object::DataSource(s)) if s.version >= 3)
                    {
                        drop(c.event(source, 4));
                    }
                }
                Some(Dragged::X { action }) => {
                    if let Some(x) = &mut self.x11 {
                        x.source_finished(true, action);
                    }
                }
                None => {}
            },
            // set_actions
            4 => {
                let (wanted, preferred) = (a.u32(), a.u32());
                let Some((_, actions, _)) = self.drag_source() else {
                    return;
                };
                let both = wanted & actions;
                let action = [preferred, COPY, MOVE, 4]
                    .into_iter()
                    .find(|&k| k != 0 && both & k == k && k.is_power_of_two())
                    .unwrap_or(0);
                let Some(d) = &mut self.drag else {
                    return;
                };
                d.answered |= d.accepted;
                if d.action == action {
                    return;
                }
                d.action = action;
                if version >= 3 {
                    if let Some(c) = self.clients[i].as_mut() {
                        drop(c.event(id, 2).u32(action));
                    }
                    self.tell_source(3, |c, source| drop(c.event(source, 5).u32(action)));
                }
            }
            _ => {}
        }
    }
}
