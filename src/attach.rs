//! Attaching to a container that runs. The process outside the sandbox, which outlives the
//! command that started the container, holds its input and gets its output: here it serves both on
//! a named pipe of this user, where `attach`, `run -t`, `start -ai` and the Engine API connect.
//! Each piece on the pipe has a byte that says what it is, its length and its bytes.

use crate::api::net::{Listener, Reader, Stream, connect_pipe};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// For the process that holds the container: the pipe to serve on, how many are to be connected
/// before the program starts, and the rows and columns of their terminal (0: not known), so that
/// they miss nothing.
pub const VAR_AWAITED: &str = "ELFO_ATTACH";

/// For a container that runs outside the sandbox: another process holds its input and output, and
/// serves them on this pipe.
pub const VAR_HELD: &str = "ELFO_HELD";

/// The field of a running container with the name of its pipe.
pub const FIELD: &str = "attach";

pub const STDOUT: u8 = 1;
pub const STDERR: u8 = 2;
/// To the attached: how the container ended.
const CODE: u8 = 3;
/// From the attached: what it wants (bits below), first of all.
const HELLO: u8 = 4;
const INPUT: u8 = 5;
/// Its input is over, and with `Hub::once` the container's. Its output goes on until the
/// container ends.
const END: u8 = 6;
/// It goes, and nothing changes for the container.
const LEAVE: u8 = 7;

/// What an attachment is for.
#[derive(Clone, Copy)]
pub struct Wants {
    pub stdin: bool,
    pub stdout: bool,
    pub stderr: bool,
}

fn piece(kind: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + data.len());
    out.push(kind);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn next(from: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    from.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]);
    if len > 1 << 20 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; len as usize];
    from.read_exact(&mut data)?;
    Ok((head[0], data))
}

/// A name for the pipe of a run.
pub fn pipe_name() -> String {
    static LAST: AtomicU64 = AtomicU64::new(0);
    format!(
        r"\\.\pipe\elfo-attach-{}-{}",
        std::process::id(),
        &crate::resources::random_id(&LAST.fetch_add(1, SeqCst).to_string())[..32]
    )
}

// ---- the side of the container ---------------------------------------------------------------

struct Client {
    id: usize,
    wants: Wants,
    queue: SyncSender<Arc<[u8]>>,
}

#[derive(Default)]
struct Room {
    clients: Vec<Client>,
    /// How many ever came.
    came: usize,
    over: Option<i32>,
}

pub struct Hub {
    name: String,
    room: Mutex<Room>,
    arrival: Condvar,
    /// Where what they type goes; `None` once it is closed, or without `-i`.
    input: Mutex<Option<File>>,
    /// The end of the input of an attached client closes the container's (`StdinOnce`).
    once: bool,
    /// Those being written to, and how much was.
    writing: AtomicUsize,
    written: AtomicU64,
}

/// How many pieces wait for a client that reads slowly before the container does too.
const QUEUE: usize = 128;

impl Hub {
    /// `input`: the container's, if it takes one. `once`: see `Hub::once`; never with a terminal.
    pub fn open(input: Option<File>, once: bool) -> Option<Arc<Hub>> {
        let awaited = awaited();
        let name = awaited
            .as_ref()
            .map_or_else(pipe_name, |(name, ..)| name.clone());
        let mut listener = Listener::open(&format!("npipe://{name}")).ok()?;
        let hub = Arc::new(Hub {
            name,
            room: Mutex::default(),
            arrival: Condvar::new(),
            input: Mutex::new(input),
            once,
            writing: AtomicUsize::new(0),
            written: AtomicU64::new(0),
        });
        let served = hub.clone();
        worker(move || {
            while let Ok(stream) = listener.accept() {
                let hub = served.clone();
                worker(move || hub.serve(stream));
            }
        })?;
        if let Some(id) = crate::status::current_id() {
            crate::status::set(id, FIELD, &hub.name);
        }
        Some(hub)
    }

    /// The pipe.
    pub fn name(&self) -> &str {
        &self.name
    }

    fn room(&self) -> MutexGuard<'_, Room> {
        self.room.lock().expect("attach mutex poisoned")
    }

    /// Those who asked for this start are here before the program writes anything.
    pub fn wait(&self) {
        let Some((_, count, _)) = awaited() else {
            return;
        };
        let _ = self
            .arrival
            .wait_timeout_while(self.room(), Duration::from_secs(10), |r| r.came < count);
    }

    fn serve(self: &Arc<Hub>, stream: Stream) {
        let mut from = BufReader::new(Reader(stream.clone()));
        let Ok((HELLO, wants)) = next(&mut from) else {
            return;
        };
        let bits = wants.first().copied().unwrap_or(0);
        let wants = Wants {
            stdin: bits & 1 != 0,
            stdout: bits & 2 != 0,
            stderr: bits & 4 != 0,
        };
        let (queue, pieces) = sync_channel::<Arc<[u8]>>(QUEUE);
        self.writing.fetch_add(1, SeqCst);
        let hub = self.clone();
        let writer = worker(move || {
            for p in pieces {
                if stream.send(&p).is_err() {
                    break;
                }
                hub.written.fetch_add(p.len() as u64, SeqCst);
            }
            stream.finish();
            hub.writing.fetch_sub(1, SeqCst);
        });
        if writer.is_none() {
            self.writing.fetch_sub(1, SeqCst);
            return;
        }
        let id = {
            let mut room = self.room();
            room.came += 1;
            let id = room.came;
            match room.over {
                Some(code) => {
                    let _ = queue.try_send(piece(CODE, &code.to_le_bytes()).into());
                }
                None => room.clients.push(Client { id, wants, queue }),
            }
            self.arrival.notify_all();
            id
        };
        loop {
            match next(&mut from) {
                Ok((INPUT, data)) if wants.stdin => self.type_in(&data),
                Ok((END, _)) if wants.stdin => self.close_input(),
                Ok((LEAVE, _)) => {
                    self.remove(id);
                    return;
                }
                Ok(_) => {}
                Err(_) => {
                    self.remove(id);
                    if wants.stdin {
                        self.close_input();
                    }
                    return;
                }
            }
        }
    }

    fn remove(&self, id: usize) {
        self.room().clients.retain(|c| c.id != id);
    }

    fn type_in(&self, data: &[u8]) {
        let mut input = self.input.lock().expect("attach mutex poisoned");
        if let Some(pipe) = input.as_mut()
            && pipe.write_all(data).is_err()
        {
            *input = None;
        }
    }

    fn close_input(&self) {
        if self.once {
            *self.input.lock().expect("attach mutex poisoned") = None;
        }
    }

    /// What the container wrote on one of its streams.
    pub fn show(&self, stream: u8, data: &[u8]) {
        // Not under the lock: one that does not read holds only the output back.
        let to: Vec<(usize, SyncSender<Arc<[u8]>>)> = (self.room().clients.iter())
            .filter(|c| match stream {
                STDERR => c.wants.stderr,
                _ => c.wants.stdout,
            })
            .map(|c| (c.id, c.queue.clone()))
            .collect();
        if to.is_empty() {
            return;
        }
        let shown: Arc<[u8]> = piece(stream, data).into();
        for (id, queue) in to {
            if queue.send(shown.clone()).is_err() {
                self.remove(id);
            }
        }
    }

    /// The container ended and everything it wrote was shown. Waits until the attached have it
    /// all, or stop reading.
    pub fn end(&self, code: i32) {
        let clients = {
            let mut room = self.room();
            room.over = Some(code);
            std::mem::take(&mut room.clients)
        };
        let last: Arc<[u8]> = piece(CODE, &code.to_le_bytes()).into();
        for c in clients {
            let limit = Instant::now() + Duration::from_secs(10);
            while matches!(c.queue.try_send(last.clone()), Err(TrySendError::Full(_)))
                && Instant::now() < limit
            {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let (mut seen, mut since) = (self.written.load(SeqCst), Instant::now());
        while self.writing.load(SeqCst) != 0 && since.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
            let written = self.written.load(SeqCst);
            if written != seen {
                (seen, since) = (written, Instant::now());
            }
        }
    }
}

fn worker(f: impl FnOnce() + Send + 'static) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("attach".into())
        .stack_size(256 << 10)
        .spawn(f)
        .ok()
}

/// `VAR_AWAITED`: the pipe, how many come and the size of their terminal.
fn awaited() -> Option<(String, usize, (u16, u16))> {
    let text = std::env::var(VAR_AWAITED).ok()?;
    let mut words = text.split(' ');
    let name = words.next()?.to_string();
    let count = words.next()?.parse().ok()?;
    let mut size = || words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
    Some((name, count, (size(), size())))
}

/// The value of `VAR_AWAITED`.
pub fn await_these(pipe: &str, count: usize, (rows, cols): (u16, u16)) -> String {
    format!("{pipe} {count} {rows} {cols}")
}

/// The size of the terminal of whoever asked for this start.
pub fn awaited_size() -> Option<(u16, u16)> {
    awaited().map(|a| a.2).filter(|s| s.0 != 0 && s.1 != 0)
}

// ---- the side of the attached ------------------------------------------------------------------

const BUSY: i32 = windows_sys::Win32::Foundation::ERROR_PIPE_BUSY as i32;

/// A connection to a container's `Hub`.
#[derive(Clone)]
pub struct Attachment(Stream);

impl Attachment {
    /// Fails if nobody serves the pipe (yet).
    pub fn connect(pipe: &str, wants: Wants) -> io::Result<Attachment> {
        let bits =
            u8::from(wants.stdin) | u8::from(wants.stdout) << 1 | u8::from(wants.stderr) << 2;
        let limit = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            match connect_pipe(pipe) {
                // Another one connected a moment ago, and the pipe is about to take the next.
                Err(e) if e.raw_os_error() == Some(BUSY) && Instant::now() < limit => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                r => break r?,
            }
        };
        stream.send(&piece(HELLO, &[bits]))?;
        Ok(Attachment(stream))
    }

    /// False once the container takes no more.
    pub fn type_in(&self, data: &[u8]) -> bool {
        data.chunks(16 << 10)
            .all(|d| self.0.send(&piece(INPUT, d)).is_ok())
    }

    pub fn end_input(&self) {
        let _ = self.0.send(&piece(END, &[]));
    }

    pub fn leave(&self) {
        let _ = self.0.send(&piece(LEAVE, &[]));
    }

    /// Hands over what the container writes (the stream and the bytes) until it ends or the
    /// attachment does, or `show` says to stop (false). The status, if the container ended.
    pub fn follow(&self, mut show: impl FnMut(u8, &[u8]) -> bool) -> Option<i32> {
        let mut from = BufReader::with_capacity(64 << 10, Reader(self.0.clone()));
        loop {
            match next(&mut from) {
                Ok((CODE, code)) => {
                    // The other side waits until its end was seen.
                    let _ = next(&mut from);
                    return code.try_into().ok().map(i32::from_le_bytes);
                }
                Ok((stream, data)) if !show(stream, &data) => return None,
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }
}

// ---- the keys that detach ------------------------------------------------------------------------

/// The bytes of `--detach-keys`: a list of keys, `a`-`z` or `ctrl-` and a character. An empty one
/// is the default, `ctrl-p,ctrl-q`.
pub fn detach_keys(keys: &str) -> Result<Vec<u8>, String> {
    if keys.is_empty() {
        return Ok(vec![0x10, 0x11]);
    }
    keys.split(',')
        .map(|k| {
            match (k.strip_prefix("ctrl-"), k.as_bytes()) {
                (None, [one]) => Some(*one),
                (Some(c), _) => match c.as_bytes() {
                    [c @ (b'a'..=b'z' | b'@' | b'[' | b'\\' | b']' | b'^' | b'_')] => {
                        Some(c & 0x1f)
                    }
                    _ => None,
                },
                _ => None,
            }
            .ok_or_else(|| format!("Unknown character: '{k}'"))
        })
        .collect()
}

/// Looks for the keys that detach in what is typed. The ones that match so far are held back, and
/// go on with the next one that does not.
pub struct Escape {
    keys: Vec<u8>,
    held: usize,
}

impl Escape {
    pub fn new(keys: Vec<u8>) -> Escape {
        Escape { keys, held: 0 }
    }

    /// What goes on to the container, and whether the sequence is complete.
    pub fn pass(&mut self, typed: &[u8]) -> (Vec<u8>, bool) {
        let mut out = Vec::with_capacity(typed.len() + self.held);
        for &b in typed {
            if b != self.keys[self.held] {
                out.extend_from_slice(&self.keys[..self.held]);
                self.held = 0;
            }
            if b == self.keys[self.held] {
                self.held += 1;
                if self.held == self.keys.len() {
                    self.held = 0;
                    return (out, true);
                }
            } else {
                out.push(b);
            }
        }
        (out, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_read_as_docker_reads_them() {
        assert_eq!(detach_keys("").unwrap(), [16, 17]);
        assert_eq!(
            detach_keys("ctrl-a,x,ctrl-[,ctrl-@").unwrap(),
            [1, b'x', 27, 0]
        );
        for bad in ["ctrl-", "ctrl-A", "ab", "a,,b", "ctrl-1", "é"] {
            assert!(detach_keys(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_that_only_begin_the_sequence_go_on() {
        let mut e = Escape::new(vec![16, 17]);
        assert_eq!(e.pass(b"ab"), (b"ab".to_vec(), false));
        assert_eq!(e.pass(&[b'c', 16]), (b"c".to_vec(), false));
        assert_eq!(e.pass(b"d"), (vec![16, b'd'], false));
        assert_eq!(e.pass(&[16, 16]), (vec![16], false));
        assert_eq!(e.pass(&[17, b'e']), (vec![], true));
    }

    #[test]
    fn output_input_and_the_end_cross_the_pipe() {
        let (mut read, write) = crate::hostfs::pipe().expect("pipe");
        let hub = Hub {
            name: String::new(),
            room: Mutex::default(),
            arrival: Condvar::new(),
            input: Mutex::new(Some(write)),
            once: true,
            writing: AtomicUsize::new(0),
            written: AtomicU64::new(0),
        };
        let (hub, name) = (Arc::new(hub), pipe_name());
        let mut listener = Listener::open(&format!("npipe://{name}")).expect("listen");
        let served = hub.clone();
        worker(move || {
            while let Ok(s) = listener.accept() {
                let hub = served.clone();
                worker(move || hub.serve(s));
            }
        });
        let all = |stdin| Wants {
            stdin,
            stdout: true,
            stderr: true,
        };
        let one = Attachment::connect(&name, all(true)).expect("connect");
        let two = Attachment::connect(&name, all(false)).expect("connect");
        while hub.room().clients.len() < 2 {
            std::thread::sleep(Duration::from_millis(1));
        }
        hub.show(STDOUT, b"out");
        hub.show(STDERR, b"err");
        assert!(one.type_in(b"typed"));
        two.leave();
        one.end_input();
        let mut typed = String::new();
        read.read_to_string(&mut typed).expect("read");
        assert_eq!(typed, "typed");
        let ending = hub.clone();
        let end = worker(move || ending.end(7)).expect("thread");
        let mut seen = Vec::new();
        let code = one.follow(|s, d| {
            seen.push((s, d.to_vec()));
            true
        });
        assert_eq!(code, Some(7));
        assert_eq!(seen, [(STDOUT, b"out".to_vec()), (STDERR, b"err".to_vec())]);
        assert_eq!(two.follow(|_, _| true), None);
        end.join().expect("end");
    }
}
