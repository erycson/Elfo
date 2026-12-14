//! Desktop mode: a window manager of the container took the screen. The whole X screen is then
//! one full-screen window of Windows, and the X server composes the windows inside it, as a
//! real X server does; the window manager places, frames and focuses them.

use super::requests::SUBSTRUCTURE_REDIRECT;
use super::*;

impl X11 {
    /// The client that manages the children of a window, when one does.
    pub(super) fn redirector(&self, window: u32) -> Option<usize> {
        self.window(window)?
            .masks
            .iter()
            .find(|m| m.1 & SUBSTRUCTURE_REDIRECT != 0)
            .map(|m| m.0)
    }

    /// Whether a window manager of the container has the screen.
    pub fn desktop(&self) -> bool {
        self.desktop
    }

    /// Follows who holds the root: called after its event masks change.
    pub(super) fn check_window_manager(&mut self) {
        let managed = self.redirector(ROOT).is_some();
        if managed == self.desktop {
            return;
        }
        self.desktop = managed;
        let (width, height) = self.screen;
        if managed {
            for id in self.toplevels() {
                self.hide(id);
            }
            if let Some(root) = self.window_mut(ROOT) {
                root.img.resize(width, height);
            }
            self.forget_window_manager();
            self.clear(
                ROOT,
                Rect {
                    x: 0,
                    y: 0,
                    w: width,
                    h: height,
                },
            );
            self.damage_all(ROOT);
        } else {
            self.hide(ROOT);
            self.dirty.clear();
            if let Some(root) = self.window_mut(ROOT) {
                root.img.resize(0, 0);
            }
            self.describe_window_manager();
            for id in self.toplevels() {
                self.damage_all(id);
            }
        }
        self.pointer_moved_under();
    }

    /// The mapped children of the root.
    fn toplevels(&self) -> Vec<u32> {
        let children = self.window(ROOT).map_or(&[][..], |w| &w.children);
        children
            .iter()
            .copied()
            .filter(|&c| c != CLIP_WINDOW && self.window(c).is_some_and(|w| w.mapped))
            .collect()
    }

    /// A program maps a window whose parent a window manager holds: the manager is asked
    /// instead. Returns whether it was.
    pub(super) fn map_requested(&mut self, i: usize, window: u32) -> bool {
        let Some(w) = self.window(window) else {
            return false;
        };
        if w.mapped || w.override_redirect || window == ROOT {
            return false;
        }
        let parent = w.parent;
        let Some(manager) = self.redirector(parent).filter(|&m| m != i) else {
            return false;
        };
        let event = xproto::MapRequestEvent {
            response_type: xproto::MAP_REQUEST_EVENT,
            sequence: 0,
            parent,
            window,
        };
        self.event(manager, event.into());
        true
    }

    /// The same for a move, a resize or a restack.
    pub(super) fn configure_requested(
        &mut self,
        i: usize,
        window: u32,
        v: &xproto::ConfigureWindowAux,
    ) -> bool {
        let Some(w) = self.window(window) else {
            return false;
        };
        if w.override_redirect || window == ROOT {
            return false;
        }
        let Some(manager) = self.redirector(w.parent).filter(|&m| m != i) else {
            return false;
        };
        let mask = [
            v.x.is_some(),
            v.y.is_some(),
            v.width.is_some(),
            v.height.is_some(),
            v.border_width.is_some(),
            v.sibling.is_some(),
            v.stack_mode.is_some(),
        ]
        .iter()
        .enumerate()
        .fold(0u16, |m, (bit, &set)| m | u16::from(set) << bit);
        let event = xproto::ConfigureRequestEvent {
            response_type: xproto::CONFIGURE_REQUEST_EVENT,
            stack_mode: v.stack_mode.unwrap_or(xproto::StackMode::ABOVE),
            sequence: 0,
            parent: w.parent,
            window,
            sibling: v.sibling.unwrap_or(0),
            x: v.x.map_or(w.x as i16, |x| x as i16),
            y: v.y.map_or(w.y as i16, |y| y as i16),
            width: v.width.map_or(w.w as u16, |w| w as u16),
            height: v.height.map_or(w.h as u16, |h| h as u16),
            border_width: v.border_width.map_or(w.border as u16, |b| b as u16),
            value_mask: mask.into(),
        };
        self.event(manager, event.into());
        true
    }

    /// A client leaves: the windows of others that it had put inside its own, the frames of a
    /// window manager, go back to the screen instead of going away with them.
    pub(super) fn save_windows(&mut self, i: usize) {
        let mine = |id: u32| (id >> ID_SHIFT) as usize == i + 1;
        let kept: Vec<u32> = self
            .resources
            .iter()
            .filter_map(|(&id, r)| match r {
                Resource::Window(w) if !mine(id) && mine(w.parent) => Some(id),
                _ => None,
            })
            .collect();
        for id in kept {
            let (x, y) = self.origin(id);
            let _ = self.reparent(id, ROOT, x, y);
        }
    }

    /// What the window of Windows of the whole screen tells.
    pub(super) fn desktop_event(&mut self, kind: u32) -> bool {
        match kind {
            // It keeps the size and place of the screen.
            E_CONFIGURE | E_MOVE => true,
            // Closing it ends the session, as ending an X server does.
            E_CLOSE => {
                for i in 0..self.clients.len() {
                    self.disconnect(i);
                }
                true
            }
            _ => false,
        }
    }
}
