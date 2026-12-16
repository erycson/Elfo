//! The HTTP/2 that BuildKit's gRPC needs, over an already upgraded connection: the server side
//! for `/grpc` and the client side for `/session`, where the daemon is the one that calls.

use super::hpack::{self, Headers};
use super::net::{Reader, Stream};
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufReader, Read};
use std::sync::{Arc, Condvar, Mutex};

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;
const CONTINUATION: u8 = 9;

const END_STREAM: u8 = 1;
const ACK: u8 = 1;
const END_HEADERS: u8 = 4;
const PADDED: u8 = 8;
const PRIORITY: u8 = 0x20;

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
/// What the peer may send before it is told it has been read.
const WINDOW: u32 = 4 << 20;
const MAX_FRAME: usize = 16 << 10;

#[derive(Default)]
struct StreamState {
    headers: Option<Headers>,
    /// The second header block: gRPC's status.
    trailers: Option<Headers>,
    data: VecDeque<u8>,
    ended: bool,
    reset: bool,
    /// The peer answered in full and wants no more of the request (`RST_STREAM NO_ERROR`).
    stopped: bool,
    send_window: i64,
}

struct State {
    streams: HashMap<u32, StreamState>,
    send_window: i64,
    initial_window: i64,
    frame: usize,
    closed: bool,
    next: u32,
}

pub struct H2 {
    out: Stream,
    /// One frame at a time (and header blocks whole).
    writing: Mutex<()>,
    state: Mutex<State>,
    changed: Condvar,
}

/// One request and its answer.
pub struct Exchange {
    pub h2: Arc<H2>,
    pub id: u32,
}

fn broken() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the connection is closed")
}

fn frame(out: &mut Vec<u8>, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
    out.push(kind);
    out.push(flags);
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(payload);
}

impl H2 {
    fn new(out: Stream) -> Arc<H2> {
        Arc::new(H2 {
            out,
            writing: Mutex::new(()),
            state: Mutex::new(State {
                streams: HashMap::new(),
                send_window: 65535,
                initial_window: 65535,
                frame: MAX_FRAME,
                closed: false,
                next: 1,
            }),
            changed: Condvar::new(),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("h2")
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let _one = self.writing.lock().expect("h2");
        self.out.send(bytes)
    }

    fn send_frame(&self, kind: u8, flags: u8, stream: u32, payload: &[u8]) -> io::Result<()> {
        let mut out = Vec::with_capacity(9 + payload.len());
        frame(&mut out, kind, flags, stream, payload);
        self.write(&out)
    }

    fn greet(&self, client: bool) -> io::Result<()> {
        let mut out = Vec::new();
        if client {
            out.extend_from_slice(PREFACE);
        }
        let mut settings = Vec::new();
        settings.extend_from_slice(&4u16.to_be_bytes()); // initial window of each stream
        settings.extend_from_slice(&WINDOW.to_be_bytes());
        frame(&mut out, SETTINGS, 0, 0, &settings);
        frame(&mut out, WINDOW_UPDATE, 0, 0, &(WINDOW * 4).to_be_bytes());
        self.write(&out)
    }

    /// Serves the requests of a connection until it closes; `handle` runs on its own thread.
    pub fn serve(
        out: Stream,
        mut input: BufReader<Reader>,
        handle: impl Fn(Exchange, Headers) + Send + Sync + 'static,
    ) -> io::Result<()> {
        let h2 = H2::new(out);
        h2.greet(false)?;
        let mut preface = [0u8; 24];
        input.read_exact(&mut preface)?;
        if preface != PREFACE {
            return Err(io::Error::other("not HTTP/2"));
        }
        h2.read(input, Some(Arc::new(handle)))
    }

    /// Takes the client side; the frames are read on a thread of their own.
    pub fn client(out: Stream, input: BufReader<Reader>) -> io::Result<Arc<H2>> {
        let h2 = H2::new(out);
        h2.greet(true)?;
        let reading = h2.clone();
        std::thread::spawn(move || {
            let _ = reading.read(input, None);
        });
        Ok(h2)
    }

    /// Starts a request (client side).
    pub fn open(self: &Arc<H2>, headers: &[(&str, &str)]) -> io::Result<Exchange> {
        // The lock keeps the streams opening in the order of their numbers.
        let _one = self.writing.lock().expect("h2");
        let (id, max) = {
            let mut s = self.state();
            if s.closed {
                return Err(broken());
            }
            let id = s.next;
            s.next += 2;
            let window = s.initial_window;
            s.streams.insert(
                id,
                StreamState {
                    send_window: window,
                    ..StreamState::default()
                },
            );
            (id, s.frame)
        };
        self.out.send(&header_frames(id, headers, false, max))?;
        Ok(Exchange {
            h2: self.clone(),
            id,
        })
    }

    pub fn closed(&self) -> bool {
        self.state().closed
    }

    pub fn wait_closed(&self) {
        let mut s = self.state();
        while !s.closed {
            s = self.changed.wait(s).expect("h2");
        }
    }

    fn read(
        self: &Arc<H2>,
        mut input: BufReader<Reader>,
        handle: Option<Arc<dyn Fn(Exchange, Headers) + Send + Sync>>,
    ) -> io::Result<()> {
        let result = self.frames(&mut input, handle);
        self.state().closed = true;
        self.changed.notify_all();
        match result {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
            other => other,
        }
    }

    fn frames(
        self: &Arc<H2>,
        input: &mut BufReader<Reader>,
        handle: Option<Arc<dyn Fn(Exchange, Headers) + Send + Sync>>,
    ) -> io::Result<()> {
        let mut decoder = hpack::Decoder::default();
        // A header block that continues: (stream, flags of its HEADERS frame, bytes).
        let mut block: Option<(u32, u8, Vec<u8>)> = None;
        loop {
            let mut head = [0u8; 9];
            input.read_exact(&mut head)?;
            let len = u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize;
            let (kind, flags) = (head[3], head[4]);
            let stream = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) & 0x7fff_ffff;
            if len > 1 << 20 {
                return Err(io::Error::other("frame too large"));
            }
            let mut payload = vec![0u8; len];
            input.read_exact(&mut payload)?;
            match kind {
                DATA => {
                    let data = unpad(&payload, flags)?;
                    let mut s = self.state();
                    if let Some(st) = s.streams.get_mut(&stream) {
                        st.data.extend(data);
                        st.ended |= flags & END_STREAM != 0;
                    }
                    drop(s);
                    // The connection's window is given back at once; each stream's as it is read.
                    if len > 0 {
                        self.send_frame(WINDOW_UPDATE, 0, 0, &(len as u32).to_be_bytes())?;
                    }
                    let padding = len - data.len();
                    if padding > 0 {
                        self.send_frame(WINDOW_UPDATE, 0, stream, &(padding as u32).to_be_bytes())?;
                    }
                }
                HEADERS | CONTINUATION => {
                    if kind == HEADERS {
                        let mut data = unpad(&payload, flags)?;
                        if flags & PRIORITY != 0 {
                            data = data.get(5..).ok_or_else(broken)?;
                        }
                        block = Some((stream, flags, data.to_vec()));
                    } else if let Some(b) = block.as_mut().filter(|b| b.0 == stream) {
                        b.2.extend_from_slice(&payload);
                    }
                    if flags & END_HEADERS != 0
                        && let Some((id, first, bytes)) = block.take()
                    {
                        let headers = decoder.decode(&bytes)?;
                        let ended = first & END_STREAM != 0;
                        self.headers(id, headers, ended, handle.as_ref());
                    }
                }
                RST_STREAM => {
                    let clean = payload.get(..4) == Some(&[0u8; 4][..]);
                    if let Some(st) = self.state().streams.get_mut(&stream) {
                        // After a complete answer this is no failure: what came stays good.
                        if st.ended && (clean || st.stopped) {
                            st.stopped = true;
                        } else {
                            st.reset = true;
                            st.ended = true;
                        }
                    }
                }
                SETTINGS if flags & ACK == 0 => {
                    let mut s = self.state();
                    for p in payload.as_chunks::<6>().0 {
                        let value = u32::from_be_bytes([p[2], p[3], p[4], p[5]]);
                        match u16::from_be_bytes([p[0], p[1]]) {
                            4 => {
                                let delta = i64::from(value) - s.initial_window;
                                s.initial_window = i64::from(value);
                                for st in s.streams.values_mut() {
                                    st.send_window += delta;
                                }
                            }
                            5 => s.frame = (value as usize).clamp(MAX_FRAME, 1 << 20),
                            _ => {}
                        }
                    }
                    drop(s);
                    self.send_frame(SETTINGS, ACK, 0, &[])?;
                }
                PING if flags & ACK == 0 => self.send_frame(PING, ACK, 0, &payload)?,
                GOAWAY => return Ok(()),
                WINDOW_UPDATE => {
                    let add = payload
                        .get(..4)
                        .map_or(0, |p| u32::from_be_bytes([p[0], p[1], p[2], p[3]]));
                    let mut s = self.state();
                    if stream == 0 {
                        s.send_window += i64::from(add);
                    } else if let Some(st) = s.streams.get_mut(&stream) {
                        st.send_window += i64::from(add);
                    }
                }
                _ => {}
            }
            self.changed.notify_all();
        }
    }

    fn headers(
        self: &Arc<H2>,
        id: u32,
        headers: Headers,
        ended: bool,
        handle: Option<&Arc<dyn Fn(Exchange, Headers) + Send + Sync>>,
    ) {
        let mut s = self.state();
        if let Some(st) = s.streams.get_mut(&id) {
            if st.headers.is_none() {
                st.headers = Some(headers);
            } else {
                st.trailers = Some(headers);
            }
            st.ended |= ended;
        } else if let Some(handle) = handle {
            let window = s.initial_window;
            s.streams.insert(
                id,
                StreamState {
                    send_window: window,
                    ended,
                    ..StreamState::default()
                },
            );
            drop(s);
            let handle = handle.clone();
            let exchange = Exchange {
                h2: self.clone(),
                id,
            };
            std::thread::spawn(move || handle(exchange, headers));
        }
    }
}

fn unpad(payload: &[u8], flags: u8) -> io::Result<&[u8]> {
    if flags & PADDED == 0 {
        return Ok(payload);
    }
    let pad = usize::from(*payload.first().ok_or_else(broken)?);
    payload
        .get(1..payload.len().saturating_sub(pad))
        .ok_or_else(broken)
}

fn header_frames(id: u32, headers: &[(&str, &str)], end: bool, max: usize) -> Vec<u8> {
    let block = hpack::encode(headers);
    let mut out = Vec::new();
    let mut chunks = block.chunks(max).peekable();
    let mut kind = HEADERS;
    while let Some(chunk) = chunks.next() {
        let mut flags = if chunks.peek().is_none() {
            END_HEADERS
        } else {
            0
        };
        if kind == HEADERS && end {
            flags |= END_STREAM;
        }
        frame(&mut out, kind, flags, id, chunk);
        kind = CONTINUATION;
    }
    out
}

impl Exchange {
    /// A header block: the answer's head, or with `end` its trailers.
    pub fn send_headers(&self, headers: &[(&str, &str)], end: bool) -> io::Result<()> {
        let max = self.h2.state().frame;
        self.h2.write(&header_frames(self.id, headers, end, max))
    }

    pub fn send(&self, mut data: &[u8], end: bool) -> io::Result<()> {
        loop {
            let n = {
                let mut s = self.h2.state();
                loop {
                    if s.closed {
                        return Err(broken());
                    }
                    let Some(st) = s.streams.get(&self.id) else {
                        return Err(broken());
                    };
                    if st.reset || st.stopped {
                        return Err(broken());
                    }
                    let room = s.send_window.min(st.send_window);
                    if data.is_empty() || room > 0 {
                        let n = data.len().min(s.frame).min(room.max(0) as usize);
                        s.send_window -= n as i64;
                        if let Some(st) = s.streams.get_mut(&self.id) {
                            st.send_window -= n as i64;
                        }
                        break n;
                    }
                    s = self.h2.changed.wait(s).expect("h2");
                }
            };
            let last = n == data.len();
            let flags = if last && end { END_STREAM } else { 0 };
            self.h2.send_frame(DATA, flags, self.id, &data[..n])?;
            data = &data[n..];
            if last {
                return Ok(());
            }
        }
    }

    /// The trailers, after the data; the head itself when the answer was only that.
    pub fn trailers(&self) -> Headers {
        let mut s = self.h2.state();
        loop {
            let Some(st) = s.streams.get(&self.id) else {
                return Headers::new();
            };
            if st.ended || s.closed {
                return st
                    .trailers
                    .clone()
                    .or_else(|| st.headers.clone())
                    .unwrap_or_default();
            }
            s = self.h2.changed.wait(s).expect("h2");
        }
    }

    /// Waits until the peer gives up or the connection closes.
    pub fn wait_gone(&self) {
        let mut s = self.h2.state();
        while !s.closed && s.streams.get(&self.id).is_some_and(|st| !st.reset) {
            s = self.h2.changed.wait(s).expect("h2");
        }
    }

    pub fn another(&self) -> Exchange {
        Exchange {
            h2: self.h2.clone(),
            id: self.id,
        }
    }
}

impl Read for Exchange {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = {
            let mut s = self.h2.state();
            loop {
                let closed = s.closed;
                let st = s.streams.get_mut(&self.id).ok_or_else(broken)?;
                if st.reset {
                    return Err(broken());
                }
                if !st.data.is_empty() {
                    let n = buf.len().min(st.data.len());
                    for (to, from) in buf.iter_mut().zip(st.data.drain(..n)) {
                        *to = from;
                    }
                    break n;
                }
                if st.ended {
                    return Ok(0);
                }
                if closed {
                    return Err(broken());
                }
                s = self.h2.changed.wait(s).expect("h2");
            }
        };
        if n > 0 {
            let _ = self
                .h2
                .send_frame(WINDOW_UPDATE, 0, self.id, &(n as u32).to_be_bytes());
        }
        Ok(n)
    }
}
