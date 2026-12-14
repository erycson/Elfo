//! What a window manager does with the windows of the screen: titles, states, and the
//! messages of the ICCCM and EWMH conventions.

use super::*;

impl X11 {
    fn property(&mut self, window: u32, name: &str) -> Option<(u32, Vec<u8>)> {
        let atom = *self.atom_ids.get(name)?;
        let p = self.window(window)?.properties.get(&atom)?;
        Some((p.kind, p.data.clone()))
    }

    fn words(&mut self, window: u32, name: &str) -> Vec<u32> {
        self.property(window, name)
            .map(|(_, data)| {
                data.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn title(&mut self, window: u32) -> String {
        if let Some((_, data)) = self.property(window, "_NET_WM_NAME") {
            return String::from_utf8_lossy(&data).into_owned();
        }
        let utf8 = self.atom_ids.get("UTF8_STRING").copied();
        match self.property(window, "WM_NAME") {
            Some((kind, data)) if Some(kind) == utf8 => String::from_utf8_lossy(&data).into_owned(),
            // STRING is Latin-1.
            Some((_, data)) => data.iter().map(|&b| char::from(b)).collect(),
            None => String::new(),
        }
    }

    /// The program draws its own frame, or is something that has none.
    pub(super) fn undecorated(&mut self, window: u32) -> bool {
        // flags, functions, decorations: the second flag says the decorations are given.
        let hints = self.words(window, "_MOTIF_WM_HINTS");
        if hints.len() > 2 && hints[0] & 2 != 0 && hints[2] == 0 {
            return true;
        }
        let types = self.words(window, "_NET_WM_WINDOW_TYPE");
        types.iter().any(|&t| {
            self.atom_name(t).is_some_and(|n| {
                matches!(
                    n,
                    "_NET_WM_WINDOW_TYPE_SPLASH"
                        | "_NET_WM_WINDOW_TYPE_DOCK"
                        | "_NET_WM_WINDOW_TYPE_DESKTOP"
                )
            })
        })
    }

    /// Whether a window takes part in a protocol of `WM_PROTOCOLS`.
    pub(super) fn speaks(&mut self, window: u32, protocol: u32) -> bool {
        self.words(window, "WM_PROTOCOLS").contains(&protocol)
    }

    pub(super) fn protocol_message(&mut self, window: u32, protocol: u32) {
        let kind = self.intern("WM_PROTOCOLS");
        let time = self.now();
        let event = xproto::ClientMessageEvent {
            response_type: xproto::CLIENT_MESSAGE_EVENT | 0x80,
            format: 32,
            sequence: 0,
            window,
            type_: kind,
            data: [protocol, time, 0, 0, 0].into(),
        };
        if let Some(i) = self.client_of(window) {
            self.event(i, event.into());
        }
    }

    pub(super) fn set_wm_state(&mut self, window: u32, state: u32) {
        let atom = self.intern("WM_STATE");
        let mut data = state.to_le_bytes().to_vec();
        data.extend_from_slice(&[0; 4]);
        let _ = self.change_property(window, atom, atom, 32, 0, &data);
    }

    fn states(&mut self, window: u32) -> Vec<u32> {
        self.words(window, "_NET_WM_STATE")
    }

    fn set_states(&mut self, window: u32, states: &[u32]) {
        let atom = self.intern("_NET_WM_STATE");
        let kind = self.intern("ATOM");
        let data: Vec<u8> = states.iter().flat_map(|s| s.to_le_bytes()).collect();
        let _ = self.change_property(window, atom, kind, 32, 0, &data);
    }

    /// Windows maximized or restored the window.
    pub(super) fn note_window_states(&mut self, window: u32, bits: u32) {
        let fullscreen = self.intern("_NET_WM_STATE_FULLSCREEN");
        let vertical = self.intern("_NET_WM_STATE_MAXIMIZED_VERT");
        let horizontal = self.intern("_NET_WM_STATE_MAXIMIZED_HORZ");
        let old = self.states(window);
        let mut new: Vec<u32> = old
            .iter()
            .copied()
            .filter(|&s| s != fullscreen && s != vertical && s != horizontal)
            .collect();
        if bits & MAXIMIZED != 0 {
            new.extend([vertical, horizontal]);
        }
        if bits & FULL != 0 {
            new.push(fullscreen);
        }
        if new != old {
            self.set_states(window, &new);
        }
    }

    /// A message a program sent to the root window, for the window manager.
    pub(super) fn message_to_manager(&mut self, event: &[u8; 32]) {
        let word = |at: usize| {
            u32::from_le_bytes([event[at], event[at + 1], event[at + 2], event[at + 3]])
        };
        let (window, kind) = (word(4), word(8));
        let data = [word(12), word(16), word(20)];
        let Some(name) = self.atom_name(kind).map(str::to_string) else {
            return;
        };
        let host = self.window(window).and_then(|w| w.host);
        match name.as_str() {
            "_NET_WM_STATE" => self.change_states(window, data, host),
            "_NET_WM_MOVERESIZE" => {
                let action = match data[2] {
                    // The corners and sides clockwise from the top left, then the move.
                    0 => RESIZE + 5,
                    1 => RESIZE + 1,
                    2 => RESIZE + 9,
                    3 => RESIZE + 8,
                    4 => RESIZE + 10,
                    5 => RESIZE + 2,
                    6 => RESIZE + 6,
                    7 => RESIZE + 4,
                    8 => MOVE,
                    _ => return,
                };
                if let Some(host) = host {
                    server::request(ACTION, &[host, action], &[]);
                }
            }
            // IconicState.
            "WM_CHANGE_STATE" if data[0] == 3 => {
                if let Some(host) = host {
                    server::request(ACTION, &[host, MINIMIZE], &[]);
                }
            }
            "_NET_ACTIVE_WINDOW" if self.viewable(window) => self.set_focus(window, 2),
            _ => {}
        }
    }

    /// `_NET_WM_STATE`: remove (0), add (1) or toggle (2) one or two states.
    fn change_states(&mut self, window: u32, data: [u32; 3], host: Option<u32>) {
        if self.window(window).is_none() {
            return;
        }
        let mut states = self.states(window);
        for atom in [data[1], data[2]] {
            if atom == 0 {
                continue;
            }
            let has = states.contains(&atom);
            let want = match data[0] {
                0 => false,
                1 => true,
                _ => !has,
            };
            if want == has {
                continue;
            }
            if want {
                states.push(atom);
            } else {
                states.retain(|&s| s != atom);
            }
            let action = match self.atom_name(atom) {
                Some("_NET_WM_STATE_FULLSCREEN") if want => FULLSCREEN,
                Some("_NET_WM_STATE_MAXIMIZED_VERT") if want => MAXIMIZE,
                Some("_NET_WM_STATE_FULLSCREEN" | "_NET_WM_STATE_MAXIMIZED_VERT") => RESTORE,
                _ => continue,
            };
            if let Some(host) = host {
                server::request(ACTION, &[host, action], &[]);
            }
        }
        self.set_states(window, &states);
    }

    pub(super) fn property_changed(&mut self, window: u32, property: u32) {
        if window == CLIP_WINDOW {
            self.clipboard_part(property);
            return;
        }
        if self.atom_name(property) == Some("WM_NORMAL_HINTS") {
            self.tell_limits(window);
            return;
        }
        let title = matches!(self.atom_name(property), Some("WM_NAME" | "_NET_WM_NAME"));
        if title && let Some(host) = self.window(window).and_then(|w| w.host) {
            let title = self.title(window);
            server::request(TITLE, &[host], title.as_bytes());
        }
    }

    /// Gives its window of Windows the smallest and largest sizes of `WM_NORMAL_HINTS`.
    pub(super) fn tell_limits(&mut self, window: u32) {
        /// Which of the hints are set.
        const MIN_SIZE: u32 = 1 << 4;
        const MAX_SIZE: u32 = 1 << 5;
        let Some(host) = self.window(window).and_then(|w| w.host) else {
            return;
        };
        let words: Vec<u32> = self
            .property(window, "WM_NORMAL_HINTS")
            .map(|(_, data)| {
                data.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
                    .collect()
            })
            .unwrap_or_default();
        let word = |at: usize| words.get(at).copied().unwrap_or(0);
        let pair = |flag: u32, at: usize| {
            if word(0) & flag != 0 {
                [word(at), word(at + 1)]
            } else {
                [0; 2]
            }
        };
        let [a, b] = pair(MIN_SIZE, 5);
        let [c, d] = pair(MAX_SIZE, 7);
        server::send_limits(host, [a, b, c, d]);
    }

    /// An override-redirect window moved: its window of Windows follows.
    pub(super) fn moved_toplevel(&mut self, window: u32) {
        let Some(w) = self.window_mut(window) else {
            return;
        };
        let at = (w.x + w.border, w.y + w.border);
        let Some(host) = w.host else {
            return;
        };
        if w.override_redirect && w.placed != at {
            w.placed = at;
            server::request(PLACE, &[host, at.0 as u32, at.1 as u32], &[]);
        }
    }
}
