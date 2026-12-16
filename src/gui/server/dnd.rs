//! Drag and drop between Wayland programs (`wl_data_device.start_drag`): while the button is held
//! the pointer belongs to the drag, and the window server names the window under it.

use super::super::drag::URI_TYPE;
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

/// A drag under way.
pub struct Drag {
    client: usize,
    /// The source: 0 keeps the drag inside the client.
    source: u32,
    icon: u32,
    /// The window and the surface under the pointer, and the offers made to its client.
    focus: Option<(u32, usize, u32, Vec<u32>)>,
    accepted: bool,
    action: u32,
}

impl Server {
    pub(super) fn start_drag(&mut self, i: usize, source: u32, icon: u32) {
        if self.drag.is_some() {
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
            client: i,
            source,
            icon,
            focus: None,
            accepted: false,
            action: 0,
        });
        request(DRAG, &[1], &[]);
    }

    /// The events of the pointer while a drag is under way. Whether this was one of them.
    pub(super) fn drag_event(&mut self, kind: u32, window: u32, a: i32, b: i32) -> bool {
        if self.drag.is_none() {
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

    /// The source of the drag: its client, id, types, actions and version.
    fn drag_source(&self) -> Option<(usize, u32, Vec<String>, u32, u32)> {
        let drag = self.drag.as_ref()?;
        let c = self.clients[drag.client].as_ref()?;
        match c.objects.get(&drag.source) {
            Some(Object::DataSource(s)) => Some((
                drag.client,
                drag.source,
                s.types.clone(),
                s.actions,
                s.version,
            )),
            _ => None,
        }
    }

    /// An event of the source.
    fn tell_source(&mut self, opcode: u16, from: u32, argument: Option<u32>) {
        let Some((i, source, _, _, version)) = self.drag_source() else {
            return;
        };
        if version < from {
            return;
        }
        if let Some(c) = self.clients[i].as_mut() {
            let event = c.event(source, opcode);
            match argument {
                Some(a) => drop(event.u32(a)),
                None => drop(event),
            }
        }
    }

    fn drag_over(&mut self, window: u32, x: i32, y: i32) {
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
        let Some(drag) = &self.drag else {
            return;
        };
        let (from, source) = (drag.client, drag.source);
        if drag.focus.as_ref().is_none_or(|f| f.0 != window) {
            self.drag_leave();
            // Without a source the drag is the client's own affair.
            if source == 0 && j != from {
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
                if let Some((_, _, types, actions, _)) = &offered {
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
                drag.focus = Some((window, j, surface, offers));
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
        let Some((_, j, _, _)) = self.drag.as_mut().and_then(|d| d.focus.take()) else {
            return;
        };
        if let Some(drag) = &mut self.drag {
            drag.accepted = false;
            drag.action = 0;
        }
        if let Some(c) = self.clients[j].as_mut() {
            for device in c.of_kind(|o| matches!(o, Object::DataDevice(_))) {
                drop(c.event(device, 2));
            }
        }
        // target: nothing is accepted.
        if let Some((i, source, ..)) = self.drag_source()
            && let Some(c) = self.clients[i].as_mut()
        {
            drop(c.event(source, 0).u32(0));
        }
    }

    /// The button was released: the drop, or nothing.
    fn drag_end(&mut self) {
        let taken = self.drag.as_ref().is_some_and(|d| {
            let Some((_, j, _, offers)) = &d.focus else {
                return false;
            };
            // From version 3 on an action must have been agreed on too.
            let newer = offers.iter().any(|id| {
                matches!(
                    self.clients[*j].as_ref().and_then(|c| c.objects.get(id)),
                    Some(Object::DataOffer(Offer::Drag { version: 3.. }))
                )
            });
            d.source == 0 || (d.accepted && (!newer || d.action != 0))
        });
        if taken {
            let j = self
                .drag
                .as_ref()
                .and_then(|d| d.focus.as_ref())
                .map(|f| f.1);
            if let Some(c) = j.and_then(|j| self.clients[j].as_mut()) {
                for device in c.of_kind(|o| matches!(o, Object::DataDevice(_))) {
                    drop(c.event(device, 4));
                    drop(c.event(device, 2));
                }
            }
            // dnd_drop_performed
            self.tell_source(3, 3, None);
        } else {
            self.drag_leave();
            // cancelled
            self.tell_source(2, 0, None);
        }
        // The source stays known to the offers, which may still be read.
        self.dragged = self.drag.take().map(|d| (d.client, d.source));
        request(DRAG, &[0], &[]);
    }

    /// The drag left every window: a Wayland source is asked for its files or text, an X one by
    /// the X server.
    pub(super) fn drag_out(&mut self) {
        let Some((i, source, types, ..)) = self.drag_source() else {
            if let Some(x) = &mut self.x11 {
                x.drag_out();
            }
            return;
        };
        let wanted = [URI_TYPE, "text/plain;charset=utf-8", "text/plain"];
        let Some(kind) = wanted.iter().find(|&&w| types.iter().any(|t| t == w)) else {
            return;
        };
        let Ok((read, write)) = files::create_pipe(O_CLOEXEC) else {
            return;
        };
        files::setfl(read, O_NONBLOCK);
        let Some(c) = self.clients[i].as_mut() else {
            return;
        };
        drop(c.event(source, 1).string(kind));
        c.out_fds.push(write);
        self.incoming.push(Incoming {
            client: i,
            fd: read,
            image: false,
            export: true,
            data: Vec::new(),
        });
        self.flush(i);
    }

    /// A client that ends takes its drag with it.
    pub(super) fn forget_drags(&mut self, i: usize) {
        if self.dragged.is_some_and(|d| d.0 == i) {
            self.dragged = None;
        }
        if let Some(d) = &mut self.drag {
            if d.focus.as_ref().is_some_and(|f| f.1 == i) {
                d.focus = None;
            }
            if d.client == i {
                self.drag_leave();
                self.drag = None;
                request(DRAG, &[0], &[]);
            }
        }
    }

    /// The icon of the drag is the cursor over the window.
    pub(super) fn show_icon(&mut self, window: u32) {
        let Some(drag) = &self.drag else {
            return;
        };
        let (i, icon) = (drag.client, drag.icon);
        if let Some(c) = self.clients[i].as_mut()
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
                }
                if let Some((j, source, ..)) = self.drag_source()
                    && let Some(c) = self.clients[j].as_mut()
                {
                    let event = c.event(source, 0);
                    match kind.is_empty() {
                        true => drop(event.u32(0)),
                        false => drop(event.string(&kind)),
                    }
                }
            }
            // receive: the source writes to the descriptor of the target.
            1 => {
                let kind = a.string().to_string();
                let Some(fd) = self.clients[i].as_mut().and_then(|c| c.fds.pop_front()) else {
                    return;
                };
                let from = self
                    .drag
                    .as_ref()
                    .map(|d| (d.client, d.source))
                    .or(self.dragged);
                let Some((j, source)) = from else {
                    files::close(fd);
                    return;
                };
                match self.clients[j].as_mut() {
                    Some(c) if matches!(c.objects.get(&source), Some(Object::DataSource(_))) => {
                        drop(c.event(source, 1).string(&kind));
                        c.out_fds.push(fd);
                        self.flush(j);
                    }
                    _ => {
                        files::close(fd);
                    }
                }
            }
            2 => {
                if let Some(c) = self.clients[i].as_mut() {
                    c.delete(id);
                }
            }
            // finish
            3 => {
                if let Some((j, source)) = self.dragged.take()
                    && let Some(c) = self.clients[j].as_mut()
                    && matches!(c.objects.get(&source), Some(Object::DataSource(s)) if s.version >= 3)
                {
                    drop(c.event(source, 4));
                }
            }
            // set_actions
            4 => {
                let (wanted, preferred) = (a.u32(), a.u32());
                let Some((j, source, _, actions, _)) = self.drag_source() else {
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
                if d.action == action {
                    return;
                }
                d.action = action;
                if version >= 3 {
                    if let Some(c) = self.clients[i].as_mut() {
                        drop(c.event(id, 2).u32(action));
                    }
                    if let Some(c) = self.clients[j].as_mut()
                        && matches!(c.objects.get(&source), Some(Object::DataSource(s)) if s.version >= 3)
                    {
                        drop(c.event(source, 5).u32(action));
                    }
                }
            }
            _ => {}
        }
    }
}
