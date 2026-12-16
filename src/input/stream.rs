//! The reports of a motion sensor or touchpad, every one of which an open device gets: they are
//! queued, unlike a pad whose state is looked at from time to time.

use std::collections::VecDeque;

use super::desc::{CONTACTS, State};

/// Reports kept for a reader that is late.
const KEPT: usize = 64;

#[derive(Default)]
pub struct Stream {
    last: State,
    /// How many reports there were.
    count: u64,
    queue: VecDeque<State>,
}

impl Stream {
    pub fn new(state: State) -> Stream {
        Stream {
            last: state,
            ..Stream::default()
        }
    }

    pub fn last(&self) -> &State {
        &self.last
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn push(&mut self, state: State) {
        if self.queue.len() == KEPT {
            self.queue.pop_front();
        }
        self.queue.push_back(state.clone());
        self.last = state;
        self.count += 1;
    }

    /// The reports after the first `seen`, and how many there are now.
    pub fn since(&self, seen: u64) -> (Vec<State>, u64) {
        let new = (self.count - seen).min(self.queue.len() as u64) as usize;
        let frames = self.queue.iter().skip(self.queue.len() - new);
        (frames.cloned().collect(), self.count)
    }
}

/// The fingers on a touchpad, as `input-mt` follows them.
#[derive(Default)]
pub struct Touch {
    state: State,
    next: u16,
}

impl Touch {
    /// The state after a report with the fingers at `points` and the pad `pressed`; `None` if
    /// nothing changed.
    pub fn update(
        &mut self,
        points: [Option<(i32, i32)>; CONTACTS],
        pressed: bool,
    ) -> Option<State> {
        let mut state = self.state.clone();
        for (n, point) in points.into_iter().enumerate() {
            let c = &mut state.contacts[n];
            match point {
                Some((x, y)) => {
                    if c.id < 0 {
                        c.id = i32::from(self.next);
                        self.next = self.next.wrapping_add(1);
                    }
                    (c.x, c.y) = (x, y);
                }
                None => c.id = -1,
            }
            if state.contacts[n] != self.state.contacts[n] {
                state.slot = n as u8;
            }
        }
        let fingers = state.contacts.iter().filter(|c| c.id >= 0).count();
        // The single-touch axes follow the oldest finger.
        let oldest = state
            .contacts
            .iter()
            .filter(|c| c.id >= 0)
            .max_by_key(|c| self.next.wrapping_sub(c.id as u16));
        // BTN_LEFT, BTN_TOOL_FINGER, BTN_TOUCH, BTN_TOOL_DOUBLETAP.
        state.keys = u128::from(pressed)
            | u128::from(fingers == 1) << 1
            | u128::from(fingers > 0) << 2
            | u128::from(fingers == 2) << 3;
        let at = state.contacts[usize::from(state.slot)];
        let (x, y) = oldest.map_or((state.axes[0], state.axes[1]), |c| (c.x, c.y));
        state.axes = vec![x, y, i32::from(state.slot), at.x, at.y, at.id];
        (state != self.state).then(|| {
            self.state = state.clone();
            state
        })
    }

    /// Nothing on it, as it is before the first report.
    pub fn new() -> Touch {
        Touch {
            state: State {
                axes: vec![0, 0, 0, 0, 0, -1],
                ..State::default()
            },
            next: 0,
        }
    }

    pub fn state(&self) -> State {
        self.state.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingers_keep_their_slots_and_ids() {
        let mut touch = Touch::new();
        let one = touch.update([Some((10, 20)), None], false).unwrap();
        assert_eq!(one.keys, 0b0110);
        assert_eq!(one.axes, [10, 20, 0, 10, 20, 0]);
        assert_eq!(touch.update([Some((10, 20)), None], false), None);
        let two = touch
            .update([Some((11, 20)), Some((30, 40))], true)
            .unwrap();
        assert_eq!(two.keys, 0b1101);
        assert_eq!(two.axes, [11, 20, 1, 30, 40, 1]);
        // The first leaves: the single-touch axes go to the other.
        let left = touch.update([None, Some((30, 40))], false).unwrap();
        assert_eq!(
            left.contacts[0],
            Contact {
                id: -1,
                x: 11,
                y: 20
            }
        );
        assert_eq!(left.axes, [30, 40, 0, 11, 20, -1]);
    }

    use super::super::desc::Contact;

    #[test]
    fn a_late_reader_gets_the_last_reports() {
        let mut stream = Stream::default();
        for stamp in 0..100 {
            stream.push(State {
                stamp,
                ..State::default()
            });
        }
        let (frames, count) = stream.since(0);
        assert_eq!((frames.len(), frames[0].stamp, count), (KEPT, 36, 100));
        assert_eq!(stream.since(99).0.len(), 1);
    }
}
