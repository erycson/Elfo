//! XDND, the drag and drop of X: what Windows drops on a window reaches the program under the
//! pointer, with the server as the source of the drag.

use super::*;
use crate::gui::drag::Dropped;

/// The newest version of the protocol.
const VERSION: u32 = 5;

/// A drop on its way to a program.
pub struct Drag {
    target: u32,
    pub(super) client: usize,
    pub(super) data: Dropped,
    /// The place, on the screen.
    place: u32,
    /// Times the program may still say no before the drag leaves: some first look at the data.
    patience: u8,
}

impl X11 {
    /// Drops on the window of Windows `host`, at a place of it.
    pub fn drop_at(&mut self, host: u32, x: i32, y: i32, data: Dropped) {
        let Some(window) = self.hosted(host) else {
            return;
        };
        let origin = self.origin(window);
        let at = (origin.0 + x, origin.1 + y);
        // The first window under the point that says it takes drops.
        let aware = self.intern("XdndAware");
        let mut target = window;
        let mut version = None;
        for _ in 0..64 {
            version = self
                .window(target)
                .and_then(|w| w.properties.get(&aware))
                .and_then(|p| p.data.first().copied());
            if version.is_some() {
                break;
            }
            let (ox, oy) = self.origin(target);
            target = self.child_at(target, at.0 - ox, at.1 - oy);
            if target == 0 {
                break;
            }
        }
        let Some(version) = version else {
            return;
        };
        let Some(client) = ((target >> ID_SHIFT) as usize).checked_sub(1) else {
            return;
        };
        let version = u32::from(version).min(VERSION);
        let types: Vec<u32> = data.types().iter().map(|t| self.intern(t)).collect();
        if types.is_empty() {
            return;
        }
        let kind = |k: usize| types.get(k).copied().unwrap_or(0);
        self.input.drag = Some(Drag {
            target,
            client,
            data,
            place: (at.0 as u32) << 16 | (at.1 as u32 & 0xffff),
            patience: 3,
        });
        self.tell_target(
            "XdndEnter",
            [CLIP_WINDOW, version << 24, kind(0), kind(1), kind(2)],
        );
        self.position();
    }

    fn position(&mut self) {
        let Some(place) = self.input.drag.as_ref().map(|d| d.place) else {
            return;
        };
        let time = self.now();
        let copy = self.intern("XdndActionCopy");
        self.tell_target("XdndPosition", [CLIP_WINDOW, 0, place, time, copy]);
    }

    fn tell_target(&mut self, kind: &str, data: [u32; 5]) {
        let kind = self.intern(kind);
        let Some(drag) = &self.input.drag else {
            return;
        };
        let (client, window) = (drag.client, drag.target);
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
        let (kind, flags) = (word(8), word(16));
        let name = self.atom_name(kind).map(str::to_string);
        match name.as_deref() {
            Some("XdndStatus") => {
                let time = self.now();
                if flags & 1 != 0 {
                    self.tell_target("XdndDrop", [CLIP_WINDOW, 0, time, 0, 0]);
                } else if let Some(d) = &mut self.input.drag
                    && d.patience > 0
                {
                    d.patience -= 1;
                    self.position();
                } else {
                    self.tell_target("XdndLeave", [CLIP_WINDOW, 0, 0, 0, 0]);
                    self.input.drag = None;
                }
            }
            Some("XdndFinished") => self.input.drag = None,
            _ => {}
        }
    }

    /// Answers a program that asks for the dropped data.
    pub(super) fn give_drop(&mut self, requestor: u32, target: u32, property: u32) -> bool {
        let Some(name) = self.atom_name(target).map(str::to_string) else {
            return false;
        };
        let Some(drag) = &self.input.drag else {
            return false;
        };
        if name == "TARGETS" {
            let types = drag.data.types();
            let data: Vec<u8> = types
                .iter()
                .flat_map(|t| self.intern(t).to_le_bytes())
                .collect();
            let kind = self.intern("ATOM");
            return self
                .change_property(requestor, property, kind, 32, 0, &data)
                .is_ok();
        }
        let Some(data) = drag.data.get(&name).map(<[u8]>::to_vec) else {
            return false;
        };
        self.change_property(requestor, property, target, 8, 0, &data)
            .is_ok()
    }
}
