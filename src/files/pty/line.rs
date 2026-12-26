//! The line discipline of a terminal, as `n_tty` of Linux: what is typed is edited, echoed and
//! turned into signals, and what programs write gets its line ends. It is plain data, which
//! lives in the common memory: whoever types or writes runs it with the lock held.

use super::termios::*;
use crate::shape::shared;

/// `N_TTY_BUF_SIZE`: the longest line, and what waits to be read.
const INPUT: usize = 4096;
/// What is typed and does not fit there yet (`tty_buffer_set_limit` of a pty).
const PENDING: usize = 8192;
const OUTPUT: usize = 32 << 10;
/// Of the output, what only the echo may take: it does not wait for room.
const ECHO_ROOM: usize = 4096;
/// `__DISABLED_CHAR`: no key, and in the input the end of file of `^D`.
const DISABLED: u8 = 0;

pub const SIGINT: u32 = 2;
pub const SIGQUIT: u32 = 3;
pub const SIGTSTP: u32 = 20;

/// Status bits of the packet mode.
pub const PKT_FLUSHREAD: u8 = 1;
pub const PKT_FLUSHWRITE: u8 = 2;
pub const PKT_STOP: u8 = 4;
pub const PKT_START: u8 = 8;
pub const PKT_NOSTOP: u8 = 16;
pub const PKT_DOSTOP: u8 = 32;

/// Positions only grow: their rest by the size is the place in the buffer.
struct Ring<const N: usize> {
    head: usize,
    tail: usize,
    bytes: [u8; N],
}
shared!(impl[const N: usize] Ring<N> { head, tail, bytes });

impl<const N: usize> Ring<N> {
    fn len(&self) -> usize {
        self.head - self.tail
    }

    fn room(&self) -> usize {
        N - self.len()
    }

    /// Without room the byte is lost.
    fn put(&mut self, b: u8) {
        if self.room() > 0 {
            self.bytes[self.head % N] = b;
            self.head += 1;
        }
    }

    /// Puts as much of `data` as there is room for.
    fn extend(&mut self, data: &[u8]) -> usize {
        let n = data.len().min(self.room());
        let at = self.head % N;
        let first = n.min(N - at);
        self.bytes[at..at + first].copy_from_slice(&data[..first]);
        self.bytes[..n - first].copy_from_slice(&data[first..n]);
        self.head += n;
        n
    }

    /// Takes up to `most` bytes.
    fn take(&mut self, buf: &mut [u8], most: usize) -> usize {
        let n = buf.len().min(self.len()).min(most);
        let at = self.tail % N;
        let first = n.min(N - at);
        buf[..first].copy_from_slice(&self.bytes[at..at + first]);
        buf[first..n].copy_from_slice(&self.bytes[..n - first]);
        self.tail += n;
        n
    }
}

/// Zeroed is valid once [`Line::start`] ran.
#[repr(C)]
pub struct Line {
    term: Term,
    /// `c_ispeed` and `c_ospeed` of `struct termios2`.
    pub speeds: [u32; 2],
    // Of the input: the end of what was typed, of what is edited no more, and what was read.
    read_head: usize,
    canon_head: usize,
    read_tail: usize,
    /// Which bytes end a line.
    ends: [u64; INPUT / 64],
    input: [u8; INPUT],
    column: u32,
    canon_column: u32,
    /// The next character is taken as it is.
    literal: bool,
    /// In the middle of what `ECHOPRT` shows between `\` and `/`.
    erasing: bool,
    /// `^S`, or `tcflow` (which only `tcflow` undoes).
    stopped: bool,
    stopped_by_call: bool,
    pub packet: bool,
    /// What the next read of the master in packet mode says.
    pub status: u8,
    /// With the output stopped, where it was.
    shown: usize,
    pending: Ring<PENDING>,
    output: Ring<OUTPUT>,
}
shared!(Line {
    term,
    speeds,
    read_head,
    canon_head,
    read_tail,
    ends,
    input,
    column,
    canon_column,
    literal,
    erasing,
    stopped,
    stopped_by_call,
    packet,
    status,
    shown,
    pending,
    output,
});

/// `isalnum` of the kernel (Latin-1).
fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || (c >= 0xC0 && c != 0xD7 && c != 0xF7) || c == b'_'
}

fn is_control(c: u8) -> bool {
    c < 32 || c == 127
}

impl Line {
    pub fn start(&mut self) {
        // SAFETY: plain data, for which zeroes are valid.
        unsafe { std::ptr::write_bytes(self, 0, 1) };
        self.term = SANE;
        self.speeds = [38400; 2];
    }

    pub fn term(&self) -> Term {
        self.term
    }

    fn l(&self, bit: u32) -> bool {
        self.term.l & bit != 0
    }

    fn i(&self, bit: u32) -> bool {
        self.term.i & bit != 0
    }

    fn o(&self, bit: u32) -> bool {
        self.term.o & bit != 0
    }

    fn canonical(&self) -> bool {
        self.l(ICANON) && !self.l(EXTPROC)
    }

    // ---- settings ----

    pub fn set_term(&mut self, t: Term) {
        let old = std::mem::replace(&mut self.term, t);
        if (old.l ^ t.l) & (ICANON | EXTPROC) != 0 {
            self.ends = [0; INPUT / 64];
            if t.l & ICANON == 0 || self.read_head == self.read_tail {
                self.canon_head = self.read_tail;
            } else {
                // What was typed before can be read, as if its line had ended there.
                self.end_line(self.read_head - 1);
                self.canon_head = self.read_head;
            }
            self.erasing = false;
            self.literal = false;
        }
        if t.i & IXON == 0 && old.i & IXON != 0 {
            self.go_on();
        }
        if self.packet {
            let usual = |t: Term| t.i & IXON != 0 && t.cc[VSTOP] == 19 && t.cc[VSTART] == 17;
            let changed = (usual(old) != usual(t)) || (old.l ^ t.l) & EXTPROC != 0;
            if changed {
                self.status &= !(PKT_DOSTOP | PKT_NOSTOP);
                self.status |= if usual(t) { PKT_DOSTOP } else { PKT_NOSTOP };
            }
        }
    }

    fn end_line(&mut self, at: usize) {
        self.ends[at % INPUT / 64] |= 1 << (at % 64);
    }

    fn ends_line(&self, at: usize) -> bool {
        self.ends[at % INPUT / 64] & 1 << (at % 64) != 0
    }

    // ---- output ----

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    fn stop(&mut self) {
        if !self.stopped {
            self.stopped = true;
            self.shown = self.output.head;
            self.tell(PKT_STOP, PKT_START);
        }
    }

    fn go_on(&mut self) {
        if self.stopped && !self.stopped_by_call {
            self.stopped = false;
            self.tell(PKT_START, PKT_STOP);
        }
    }

    fn tell(&mut self, now: u8, no_more: u8) {
        if self.packet {
            self.status = self.status & !no_more | now;
        }
    }

    /// `tcflow` of the output.
    pub fn flow(&mut self, on: bool) {
        if on {
            self.stopped_by_call = false;
            self.go_on();
        } else {
            self.stop();
            self.stopped_by_call = true;
        }
    }

    /// `tcflow` of the input: a character for who types.
    pub fn send(&mut self, which: usize) {
        let c = self.term.cc[which];
        if c != DISABLED {
            self.output.put(c);
        }
    }

    /// Room for what programs write.
    pub fn room(&self) -> usize {
        if self.stopped {
            0
        } else {
            self.output.room().saturating_sub(ECHO_ROOM)
        }
    }

    /// What a program writes. Returns how much of it was taken.
    pub fn write(&mut self, data: &[u8]) -> usize {
        if !self.o(OPOST) {
            let n = data.len().min(self.room());
            return self.output.extend(&data[..n]);
        }
        let mut room = self.room();
        for (n, &c) in data.iter().enumerate() {
            // The most a character becomes.
            if room < 8 {
                return n;
            }
            room -= self.show(c);
        }
        data.len()
    }

    /// `do_output_char`: puts a character with its processing; returns how many it became.
    fn show(&mut self, mut c: u8) -> usize {
        let before = self.output.head;
        match c {
            b'\n' => {
                if self.o(ONLRET) {
                    self.column = 0;
                }
                if self.o(ONLCR) {
                    (self.column, self.canon_column) = (0, 0);
                    self.output.put(b'\r');
                } else {
                    self.canon_column = self.column;
                }
            }
            b'\r' => {
                if self.o(ONOCR) && self.column == 0 {
                    return 0;
                }
                if self.o(OCRNL) {
                    c = b'\n';
                    if self.o(ONLRET) {
                        (self.column, self.canon_column) = (0, 0);
                    }
                } else {
                    (self.column, self.canon_column) = (0, 0);
                }
            }
            b'\t' => {
                let spaces = 8 - (self.column & 7);
                self.column += spaces;
                if self.term.o & TABDLY == XTABS {
                    for _ in 0..spaces {
                        self.output.put(b' ');
                    }
                    return self.output.head - before;
                }
            }
            8 => self.column = self.column.saturating_sub(1),
            _ if !is_control(c) => {
                if self.o(OLCUC) {
                    c = c.to_ascii_uppercase();
                }
                if !self.continues(c) {
                    self.column += 1;
                }
            }
            _ => {}
        }
        self.output.put(c);
        self.output.head - before
    }

    /// Whether `c` goes on with a character of several bytes.
    fn continues(&self, c: u8) -> bool {
        self.i(IUTF8) && c & 0xC0 == 0x80
    }

    /// What can be read of the output.
    pub fn output(&self) -> usize {
        if self.stopped {
            self.shown.saturating_sub(self.output.tail)
        } else {
            self.output.len()
        }
    }

    pub fn take_output(&mut self, buf: &mut [u8]) -> usize {
        let most = self.output();
        self.output.take(buf, most)
    }

    pub fn flush_output(&mut self) {
        self.output.tail = self.output.head;
        self.shown = self.output.head;
        self.tell(PKT_FLUSHWRITE, 0);
    }

    // ---- echo ----

    fn echo_raw(&mut self, c: u8) {
        if self.o(OPOST) {
            self.show(c);
        } else {
            self.output.put(c);
        }
    }

    fn echo(&mut self, c: u8) {
        if self.l(ECHOCTL) && is_control(c) && c != b'\t' {
            self.output.put(b'^');
            self.output.put(c ^ 0o100);
            self.column += 2;
        } else {
            self.echo_raw(c);
        }
    }

    fn finish_erasing(&mut self) {
        if self.erasing {
            self.echo_raw(b'/');
            self.erasing = false;
        }
    }

    // ---- input ----

    /// Takes what is typed, as much as fits, and gives the signals of it to `signals`.
    pub fn type_in(&mut self, data: &[u8], signals: &mut Vec<u32>) -> usize {
        let mut taken = 0;
        loop {
            let n = self.pending.extend(&data[taken..]);
            taken += n;
            self.settle(signals);
            if n == 0 || taken == data.len() {
                return taken;
            }
        }
    }

    pub fn typing_room(&self) -> usize {
        self.pending.room()
    }

    /// Hands on what waits for room, which a read may just have made.
    pub fn settle(&mut self, signals: &mut Vec<u32>) {
        if self.pending.len() == 0 {
            return;
        }
        let mut special = self.special_characters();
        while self.pending.len() > 0 {
            let mut room = INPUT - (self.read_head - self.read_tail);
            if self.i(PARMRK) {
                room = room.div_ceil(3);
            }
            if room <= 1 {
                // A line longer than the buffer: what does not fit is lost, and it can still end.
                if !self.l(ICANON) || self.canon_head != self.read_tail {
                    return;
                }
                if room == 0 {
                    self.read_head -= 1;
                }
            }
            let mut c = [0];
            self.pending.take(&mut c, 1);
            let c = self.changed(c[0]);
            if self.literal {
                self.literal = false;
                self.plain(c);
            } else if self.l(EXTPROC) {
                self.queue(c);
            } else if special[usize::from(c / 64)] & 1 << (c % 64) != 0 {
                self.special(c, signals);
                special = self.special_characters();
            } else {
                self.plain(c);
            }
        }
    }

    fn changed(&self, mut c: u8) -> u8 {
        if self.i(ISTRIP) {
            c &= 0x7f;
        }
        if self.i(IUCLC) && self.l(IEXTEN) {
            c = c.to_ascii_lowercase();
        }
        c
    }

    fn special_characters(&self) -> [u64; 4] {
        let mut map = [0u64; 4];
        let mut set = |c: u8| map[usize::from(c / 64)] |= 1 << (c % 64);
        let cc = &self.term.cc;
        if self.i(IGNCR | ICRNL) {
            set(b'\r');
        }
        if self.i(INLCR) {
            set(b'\n');
        }
        if self.l(ICANON) {
            for c in [cc[VERASE], cc[VKILL], cc[VEOF], b'\n', cc[VEOL]] {
                set(c);
            }
            if self.l(IEXTEN) {
                for c in [cc[VWERASE], cc[VLNEXT], cc[VEOL2]] {
                    set(c);
                }
                if self.l(ECHO) {
                    set(cc[VREPRINT]);
                }
            }
        }
        if self.i(IXON) {
            set(cc[VSTART]);
            set(cc[VSTOP]);
        }
        if self.l(ISIG) {
            for c in [cc[VINTR], cc[VQUIT], cc[VSUSP]] {
                set(c);
            }
        }
        map[0] &= !(1 << DISABLED);
        map
    }

    fn queue(&mut self, c: u8) {
        self.input[self.read_head % INPUT] = c;
        self.ends[self.read_head % INPUT / 64] &= !(1 << (self.read_head % 64));
        self.read_head += 1;
    }

    /// Remembers where the line that begins here is on the screen.
    fn begin_line(&mut self) {
        if self.canon_head == self.read_head {
            self.canon_column = self.column;
        }
    }

    fn plain(&mut self, c: u8) {
        if self.stopped && self.i(IXON) && self.i(IXANY) {
            self.go_on();
        }
        if self.l(ECHO) {
            self.finish_erasing();
            self.begin_line();
            self.echo(c);
        }
        self.queue_marked(c);
    }

    fn queue_marked(&mut self, c: u8) {
        if c == 0xff && self.i(PARMRK) {
            self.queue(c);
        }
        self.queue(c);
    }

    fn special(&mut self, mut c: u8, signals: &mut Vec<u32>) {
        let cc = self.term.cc;
        if self.i(IXON) {
            if c == cc[VSTART] {
                return self.go_on();
            }
            if c == cc[VSTOP] {
                return self.stop();
            }
        }
        if self.l(ISIG) {
            let keys = [(VINTR, SIGINT), (VQUIT, SIGQUIT), (VSUSP, SIGTSTP)];
            if let Some(&(_, signal)) = keys.iter().find(|k| c == cc[k.0]) {
                signals.push(signal);
                if !self.l(NOFLSH) {
                    self.flush_output();
                    self.flush_typed();
                    self.tell(PKT_FLUSHREAD, 0);
                }
                if self.i(IXON) {
                    self.go_on();
                }
                if self.l(ECHO) {
                    self.echo(c);
                }
                return;
            }
        }
        if self.stopped && self.i(IXON) && self.i(IXANY) {
            self.go_on();
        }
        if c == b'\r' {
            if self.i(IGNCR) {
                return;
            }
            if self.i(ICRNL) {
                c = b'\n';
            }
        } else if c == b'\n' && self.i(INLCR) {
            c = b'\r';
        }
        if self.l(ICANON) && self.edit(c) {
            return;
        }
        if self.l(ECHO) {
            self.finish_erasing();
            if c == b'\n' {
                self.echo_raw(c);
            } else {
                self.begin_line();
                self.echo(c);
            }
        }
        self.queue_marked(c);
    }

    /// What a character does to the line that is typed; false if it is only one more of it.
    fn edit(&mut self, mut c: u8) -> bool {
        let cc = self.term.cc;
        let extended = self.l(IEXTEN);
        if c == cc[VERASE] || c == cc[VKILL] || (extended && c == cc[VWERASE]) {
            self.erase(c);
            return true;
        }
        if extended && c == cc[VLNEXT] {
            self.literal = true;
            if self.l(ECHO) {
                self.finish_erasing();
                if self.l(ECHOCTL) {
                    self.echo_raw(b'^');
                    self.echo_raw(8);
                }
            }
            return true;
        }
        if extended && c == cc[VREPRINT] && self.l(ECHO) {
            self.finish_erasing();
            self.echo(c);
            self.echo_raw(b'\n');
            for at in self.canon_head..self.read_head {
                self.echo(self.input[at % INPUT]);
            }
            return true;
        }
        if c == b'\n' {
            if self.l(ECHO | ECHONL) {
                self.echo_raw(b'\n');
            }
        } else if c == cc[VEOF] {
            c = DISABLED;
        } else if c == cc[VEOL] || (extended && c == cc[VEOL2]) {
            if self.l(ECHO) {
                self.begin_line();
                self.echo(c);
            }
        } else {
            return false;
        }
        self.queue(c);
        self.end_line(self.read_head - 1);
        self.canon_head = self.read_head;
        true
    }

    /// `eraser`: a character, a word or the whole line, with what shows it.
    fn erase(&mut self, key: u8) {
        let cc = self.term.cc;
        if self.read_head == self.canon_head {
            return;
        }
        let one = key == cc[VERASE];
        let word = !one && key == cc[VWERASE];
        if !one && !word {
            if !self.l(ECHO) {
                self.read_head = self.canon_head;
                return;
            }
            if !(self.l(ECHOK) && self.l(ECHOKE) && self.l(ECHOE)) {
                self.read_head = self.canon_head;
                self.finish_erasing();
                self.echo(cc[VKILL]);
                if self.l(ECHOK) {
                    self.echo_raw(b'\n');
                }
                return;
            }
        }
        let mut in_word = false;
        while self.read_head != self.canon_head {
            let mut at = self.read_head - 1;
            while self.continues(self.input[at % INPUT]) && at != self.canon_head {
                at -= 1;
            }
            let c = self.input[at % INPUT];
            if self.continues(c) {
                break;
            }
            if word {
                if is_word(c) {
                    in_word = true;
                } else if in_word {
                    break;
                }
            }
            let end = std::mem::replace(&mut self.read_head, at);
            if self.l(ECHO) {
                self.show_erased(c, at, end, one);
            }
            if one {
                break;
            }
        }
        if self.read_head == self.canon_head && self.l(ECHO) {
            self.finish_erasing();
        }
    }

    /// The character `c`, from `at` to `end`, left the line.
    fn show_erased(&mut self, c: u8, at: usize, end: usize, one: bool) {
        if self.l(ECHOPRT) {
            if !self.erasing {
                self.echo_raw(b'\\');
                self.erasing = true;
            }
            self.echo(c);
            for k in at + 1..end {
                self.echo_raw(self.input[k % INPUT]);
                self.output.put(8);
                self.column = self.column.saturating_sub(1);
            }
        } else if one && !self.l(ECHOE) {
            self.echo(self.term.cc[VERASE]);
        } else if c == b'\t' {
            let (mut columns, mut after_tab) = (0, false);
            for k in (self.canon_head..at).rev() {
                match self.input[k % INPUT] {
                    b'\t' => {
                        after_tab = true;
                        break;
                    }
                    c if is_control(c) => columns += if self.l(ECHOCTL) { 2 } else { 0 },
                    c if !self.continues(c) => columns += 1,
                    _ => {}
                }
            }
            if !after_tab {
                columns += self.canon_column;
            }
            for _ in 0..8 - (columns & 7) {
                self.output.put(8);
                self.column = self.column.saturating_sub(1);
            }
        } else {
            let wide = is_control(c);
            let times = match (wide, self.l(ECHOCTL)) {
                (true, true) => 2,
                (true, false) => 0,
                (false, _) => 1,
            };
            for _ in 0..times {
                for c in [8, b' ', 8] {
                    self.echo_raw(c);
                }
            }
        }
    }

    fn flush_typed(&mut self) {
        (self.read_head, self.canon_head, self.read_tail) = (0, 0, 0);
        self.ends = [0; INPUT / 64];
        self.erasing = false;
    }

    /// `tcflush` of the input.
    pub fn flush_input(&mut self) {
        self.pending.tail = self.pending.head;
        self.flush_typed();
    }

    /// The same, of what the other side did not even take in.
    pub fn flush_pending(&mut self) {
        self.pending.tail = self.pending.head;
    }

    // ---- reading ----

    /// Whether a read has something; a wait (`polls`) also goes by `VMIN`.
    pub fn readable(&self, polls: bool) -> bool {
        if self.canonical() {
            return self.canon_head != self.read_tail;
        }
        let cc = &self.term.cc;
        let least = if polls && cc[VTIME] == 0 && cc[VMIN] != 0 {
            usize::from(cc[VMIN])
        } else {
            1
        };
        self.read_head - self.read_tail >= least
    }

    /// `FIONREAD`: what one read gives, without the marks of `^D`.
    pub fn waiting(&self) -> usize {
        if !self.canonical() {
            return self.read_head - self.read_tail;
        }
        (self.read_tail..self.canon_head)
            .filter(|&k| !(self.ends_line(k) && self.input[k % INPUT] == DISABLED))
            .count()
    }

    /// `(VMIN, VTIME)` outside of the canonical mode.
    pub fn minimum(&self) -> Option<(u8, u8)> {
        (!self.l(ICANON)).then_some((self.term.cc[VMIN], self.term.cc[VTIME]))
    }

    /// Takes what is there into `buf`: of the canonical mode at most one line, which `true` says
    /// has ended. Only with something [`Self::readable`].
    pub fn read(&mut self, buf: &mut [u8]) -> (usize, bool) {
        let mut n = 0;
        if !self.canonical() {
            while n < buf.len() && self.read_tail != self.read_head {
                buf[n] = self.input[self.read_tail % INPUT];
                self.read_tail += 1;
                n += 1;
            }
            return (n, false);
        }
        while self.read_tail != self.canon_head {
            let at = self.read_tail;
            let (c, end) = (self.input[at % INPUT], self.ends_line(at));
            // Of a buffer that the line fills, the mark of `^D` goes with it.
            let mark = end && c == DISABLED;
            if n == buf.len() && !mark {
                return (n, true);
            }
            self.read_tail += 1;
            if end {
                self.ends[at % INPUT / 64] &= !(1 << (at % 64));
            }
            if !mark {
                buf[n] = c;
                n += 1;
            }
            if end {
                return (n, true);
            }
        }
        (n, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line() -> Box<Line> {
        // SAFETY: plain data, for which zeroes are valid.
        let mut l: Box<Line> = unsafe { Box::new_zeroed().assume_init() };
        l.start();
        l
    }

    fn keys(l: &mut Line, k: &[u8]) -> (String, Vec<u32>) {
        let mut signals = Vec::new();
        assert_eq!(l.type_in(k, &mut signals), k.len());
        (screen(l), signals)
    }

    fn screen(l: &mut Line) -> String {
        let mut buf = vec![0; OUTPUT];
        let n = l.take_output(&mut buf);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    fn read(l: &mut Line, most: usize) -> Option<String> {
        let mut buf = vec![0; most];
        l.readable(false).then(|| {
            let n = l.read(&mut buf).0;
            String::from_utf8_lossy(&buf[..n]).into_owned()
        })
    }

    #[test]
    fn a_line_is_read_once_it_ends() {
        let mut l = line();
        assert_eq!(keys(&mut l, b"ab").0, "ab");
        assert_eq!(read(&mut l, 9), None);
        assert_eq!(keys(&mut l, b"\rcd\n").0, "\r\ncd\r\n");
        assert_eq!(l.waiting(), 6);
        // One line at a time, and a long one in parts.
        assert_eq!(read(&mut l, 2).as_deref(), Some("ab"));
        assert_eq!(read(&mut l, 9).as_deref(), Some("\n"));
        assert_eq!(read(&mut l, 9).as_deref(), Some("cd\n"));
        assert_eq!(read(&mut l, 9), None);
    }

    #[test]
    fn keys_edit_the_line() {
        let mut l = line();
        assert_eq!(keys(&mut l, b"abc\x7f").0, "abc\x08 \x08");
        keys(&mut l, b"\n");
        assert_eq!(read(&mut l, 9).as_deref(), Some("ab\n"));
        assert_eq!(keys(&mut l, b"xy\x15q\n").0, "xy\x08 \x08\x08 \x08q\r\n");
        assert_eq!(read(&mut l, 9).as_deref(), Some("q\n"));
        keys(&mut l, b"one two-3  \x17\n");
        assert_eq!(read(&mut l, 9).as_deref(), Some("one two-\n"));
        // `^V` makes the next one plain, and it is shown and erased as two.
        assert_eq!(keys(&mut l, b"\x16\x03").0, "^\x08^C");
        assert_eq!(keys(&mut l, b"\x7f").0, "\x08 \x08\x08 \x08");
        assert_eq!(
            keys(&mut l, b"a\tb\x7f\x7f").0,
            "a\tb\x08 \x08\x08\x08\x08\x08\x08\x08\x08"
        );
        assert_eq!(keys(&mut l, b"\x12").0, "^R\r\na");
        // No key erases what other characters are made of, without IUTF8.
        let mut utf8 = line();
        utf8.set_term(Term {
            i: SANE.i | IUTF8,
            ..SANE
        });
        assert_eq!(
            keys(&mut utf8, "\u{e9}\x7f".as_bytes()).0,
            "\u{e9}\x08 \x08"
        );
        keys(&mut utf8, b"\n");
        assert_eq!(read(&mut utf8, 9).as_deref(), Some("\n"));
    }

    #[test]
    fn signals_drop_the_line_and_end_of_file_is_read_once() {
        let mut l = line();
        l.write(b"old");
        assert_eq!(keys(&mut l, b"x\x03"), ("^C".into(), vec![SIGINT]));
        assert_eq!(keys(&mut l, b"\x1c\x1a").1, [SIGQUIT, SIGTSTP]);
        assert_eq!(read(&mut l, 9), None);
        keys(&mut l, b"\x04");
        assert_eq!(read(&mut l, 9).as_deref(), Some(""));
        assert_eq!(read(&mut l, 9), None);
        // After text it only ends the read, even one that the text fills.
        keys(&mut l, b"abc\x04");
        assert_eq!(l.waiting(), 3);
        assert_eq!(read(&mut l, 3).as_deref(), Some("abc"));
        assert_eq!(read(&mut l, 3), None);
    }

    #[test]
    fn raw_input_passes_as_it_is() {
        let mut l = line();
        keys(&mut l, b"typed");
        l.set_term(Term {
            i: 0,
            l: SANE.l & !(ICANON | ECHO | ISIG),
            ..SANE
        });
        // What was typed for the line can be read now.
        assert_eq!(read(&mut l, 9).as_deref(), Some("typed"));
        assert_eq!(keys(&mut l, b"a\x03\r"), (String::new(), vec![]));
        assert!(l.readable(true));
        assert_eq!(read(&mut l, 9).as_deref(), Some("a\x03\r"));
        let mut t = l.term();
        t.cc[VMIN] = 3;
        l.set_term(t);
        keys(&mut l, b"ab");
        assert!(!l.readable(true) && l.readable(false));
        // And back: it is a line that ended.
        l.set_term(SANE);
        assert_eq!(read(&mut l, 9).as_deref(), Some("ab"));
    }

    #[test]
    fn output_gets_its_line_ends_and_stops() {
        let mut l = line();
        assert_eq!(l.write(b"a\nb"), 3);
        assert_eq!(screen(&mut l), "a\r\nb");
        l.write(b"c");
        keys(&mut l, b"\x13");
        assert!(l.stopped() && l.write(b"d") == 0);
        assert_eq!(keys(&mut l, b"e\x11").0, "e");
        l.set_term(Term { o: 0, ..SANE });
        l.write(b"\n\t");
        assert_eq!(screen(&mut l), "\n\t");
        l.set_term(Term {
            o: OPOST | XTABS,
            ..SANE
        });
        l.column = 3;
        l.write(b"\t\n");
        assert_eq!(screen(&mut l), "     \n");
    }

    #[test]
    fn a_line_too_long_can_still_end() {
        let mut l = line();
        keys(&mut l, &vec![b'x'; 5000]);
        keys(&mut l, b"\n");
        let long = read(&mut l, 9000).expect("line");
        assert_eq!((long.len(), long.ends_with("x\n")), (4096, true));
        // Without lines to end, what does not fit waits to be read.
        l.set_term(Term { i: 0, l: 0, ..SANE });
        let mut signals = Vec::new();
        assert_eq!(l.type_in(&vec![b'y'; 20000], &mut signals), 4095 + PENDING);
        assert_eq!(read(&mut l, 9000).map(|t| t.len()), Some(4095));
        l.settle(&mut signals);
        assert_eq!(l.waiting(), 4095);
    }
}
