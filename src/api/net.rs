//! Where the API listens: a Windows named pipe (what Docker clients use on Windows), TCP or an
//! AF_UNIX socket. A connection is read and written at the same time by different threads.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Networking::WinSock as ws;
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FlushFileBuffers,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES,
};
use windows_sys::Win32::System::Threading::CreateEventW;

pub trait Conn: Send + Sync {
    /// 0: the other side will send nothing more.
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize>;
    fn send(&self, buf: &[u8]) -> io::Result<()>;
    /// No more data goes out; what was sent still reaches the client.
    fn finish(&self);
}

pub type Stream = Arc<dyn Conn>;

pub struct Reader(pub Stream);

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv(buf)
    }
}

pub struct Writer(pub Stream);

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.send(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Pipe(HANDLE);
// SAFETY: overlapped handles may be read and written from several threads at once.
unsafe impl Send for Pipe {}
// SAFETY: same.
unsafe impl Sync for Pipe {}

impl Pipe {
    /// Runs one overlapped operation to its end.
    fn wait(&self, start: impl FnOnce(*mut OVERLAPPED) -> i32) -> io::Result<u32> {
        // SAFETY: an unnamed manual-reset event, closed below.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: all-zero is a valid OVERLAPPED.
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = event;
        let ok = start(&mut ov);
        // SAFETY: reads this thread's last error.
        let code = unsafe { GetLastError() };
        let mut done = 0u32;
        let result = if ok == 0 && code != ERROR_IO_PENDING && code != ERROR_MORE_DATA {
            Err(io::Error::from_raw_os_error(code as i32))
        } else {
            // SAFETY: waits for the operation that uses `ov`.
            if unsafe { GetOverlappedResult(self.0, &ov, &mut done, 1) } != 0 {
                Ok(done)
            } else {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(ERROR_MORE_DATA as i32) {
                    Ok(done)
                } else {
                    Err(e)
                }
            }
        };
        // SAFETY: the operation is over.
        unsafe { CloseHandle(event) };
        result
    }
}

impl Conn for Pipe {
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: the buffer outlives the operation, which `wait` finishes.
        match self
            .wait(|ov| unsafe { ReadFile(self.0, buf.as_mut_ptr(), len, std::ptr::null_mut(), ov) })
        {
            // A zero-length message is how a client says it sends no more (`CloseWrite`).
            Ok(n) => Ok(n as usize),
            Err(e) if matches!(e.raw_os_error(), Some(109 | 232 | 233)) => Ok(0),
            Err(e) => Err(e),
        }
    }

    fn send(&self, buf: &[u8]) -> io::Result<()> {
        for chunk in buf.chunks(64 << 10) {
            // SAFETY: the buffer outlives the operation, which `wait` finishes.
            self.wait(|ov| unsafe {
                WriteFile(
                    self.0,
                    chunk.as_ptr(),
                    chunk.len() as u32,
                    std::ptr::null_mut(),
                    ov,
                )
            })?;
        }
        Ok(())
    }

    fn finish(&self) {
        // The empty message is the end of the output for a client that reads messages.
        // SAFETY: a zero-length write.
        let _ =
            self.wait(|ov| unsafe { WriteFile(self.0, [].as_ptr(), 0, std::ptr::null_mut(), ov) });
        // SAFETY: waits until the client has read everything, then lets go of the pipe.
        unsafe {
            FlushFileBuffers(self.0);
            DisconnectNamedPipe(self.0);
        }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own.
        unsafe { CloseHandle(self.0) };
    }
}

struct Tcp(TcpStream);

impl Conn for Tcp {
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        (&self.0).read(buf)
    }
    fn send(&self, buf: &[u8]) -> io::Result<()> {
        (&self.0).write_all(buf)
    }
    fn finish(&self) {
        let _ = self.0.shutdown(Shutdown::Write);
    }
}

struct Unix(ws::SOCKET);

impl Conn for Unix {
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(i32::MAX as usize) as i32;
        // SAFETY: the buffer is valid for `len` bytes.
        let n = unsafe { ws::recv(self.0, buf.as_mut_ptr(), len, 0) };
        usize::try_from(n).map_err(|_| io::Error::last_os_error())
    }
    fn send(&self, mut buf: &[u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let len = buf.len().min(1 << 20) as i32;
            // SAFETY: the buffer is valid for `len` bytes.
            let n = unsafe { ws::send(self.0, buf.as_ptr(), len, 0) };
            let n = usize::try_from(n).map_err(|_| io::Error::last_os_error())?;
            buf = &buf[n..];
        }
        Ok(())
    }
    fn finish(&self) {
        // SAFETY: the socket is open.
        unsafe { ws::shutdown(self.0, ws::SD_SEND) };
    }
}

impl Drop for Unix {
    fn drop(&mut self) {
        // SAFETY: the socket is this value's own.
        unsafe { ws::closesocket(self.0) };
    }
}

/// The client end of a named pipe of this machine (an SSH agent).
pub fn connect_pipe(path: &str) -> io::Result<Stream> {
    let name: Vec<u16> = path.replace('/', "\\").encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name; the handle goes to `Pipe`, which closes it.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(Arc::new(Pipe(h)))
}

/// Carries bytes both ways until both sides are done.
pub fn bridge(a: &Stream, b: &Stream) {
    fn pump(from: &Stream, to: &Stream) {
        let mut buf = [0u8; 16 << 10];
        while let Ok(n @ 1..) = from.recv(&mut buf) {
            if to.send(&buf[..n]).is_err() {
                break;
            }
        }
    }
    let (from, to) = (a.clone(), b.clone());
    let forth = std::thread::spawn(move || {
        pump(&from, &to);
        to.finish();
    });
    pump(b, a);
    a.finish();
    let _ = forth.join();
}

pub enum Listener {
    Pipe { path: Vec<u16>, next: Option<usize> },
    Tcp(TcpListener),
    Unix(ws::SOCKET),
}

/// A pipe instance that only the current user (and the system) may open.
fn pipe_instance(path: &[u16], first: bool) -> io::Result<HANDLE> {
    let sddl: Vec<u16> = "D:P(A;;GA;;;OW)(A;;GA;;;SY)\0".encode_utf16().collect();
    let mut sd = std::ptr::null_mut();
    // SAFETY: a constant descriptor string; `sd` is freed below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut sd,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let first = if first {
        FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        0
    };
    // SAFETY: `path` is NUL-terminated and `sa` is valid during the call.
    let h = unsafe {
        CreateNamedPipeW(
            path.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | first,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 << 10,
            64 << 10,
            0,
            &sa,
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: allocated by the conversion above.
    unsafe { LocalFree(sd) };
    if h == INVALID_HANDLE_VALUE {
        return Err(error);
    }
    Ok(h)
}

fn unix_listener(path: &str) -> io::Result<ws::SOCKET> {
    let mut address = [0u8; 110];
    if path.len() >= 108 {
        return Err(io::Error::other("the socket path is too long"));
    }
    address[..2].copy_from_slice(&ws::AF_UNIX.to_le_bytes());
    address[2..2 + path.len()].copy_from_slice(path.as_bytes());
    // SAFETY: WinSock is started before its first use; the address is a full sockaddr_un.
    unsafe {
        let mut data: ws::WSADATA = std::mem::zeroed();
        ws::WSAStartup(0x202, &mut data);
        let s = ws::socket(i32::from(ws::AF_UNIX), ws::SOCK_STREAM, 0);
        if s == ws::INVALID_SOCKET {
            return Err(io::Error::last_os_error());
        }
        // Leftover of a previous server.
        let _ = std::fs::remove_file(path);
        if ws::bind(s, address.as_ptr().cast(), address.len() as i32) != 0 || ws::listen(s, 64) != 0
        {
            let e = io::Error::last_os_error();
            ws::closesocket(s);
            return Err(e);
        }
        Ok(s)
    }
}

impl Listener {
    /// `npipe:////./pipe/name`, `tcp://host:port` or `unix://path`.
    pub fn open(at: &str) -> Result<Listener, String> {
        let fail = |e: io::Error| format!("cannot listen on {at}: {e}");
        if let Some(path) = at.strip_prefix("npipe://") {
            let path: Vec<u16> = path.replace('/', "\\").encode_utf16().chain([0]).collect();
            let first = pipe_instance(&path, true).map_err(fail)?;
            Ok(Listener::Pipe {
                path,
                next: Some(first as usize),
            })
        } else if let Some(address) = at.strip_prefix("tcp://") {
            TcpListener::bind(address).map(Listener::Tcp).map_err(fail)
        } else if let Some(path) = at.strip_prefix("unix://") {
            unix_listener(path).map(Listener::Unix).map_err(fail)
        } else {
            Err(format!(
                "invalid address: {at} (npipe://, tcp:// or unix://)"
            ))
        }
    }

    pub fn accept(&mut self) -> io::Result<Stream> {
        match self {
            Listener::Pipe { path, next } => {
                let h = match next.take() {
                    Some(h) => h as HANDLE,
                    None => pipe_instance(path, false)?,
                };
                let pipe = Pipe(h);
                // SAFETY: an overlapped connect, finished by `wait`.
                let connected = pipe.wait(|ov| unsafe { ConnectNamedPipe(h, ov) });
                match connected {
                    Err(e) if e.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) => Err(e),
                    _ => {
                        // The next client finds an instance waiting.
                        *next = Some(pipe_instance(path, false)? as usize);
                        Ok(Arc::new(pipe))
                    }
                }
            }
            Listener::Tcp(l) => {
                let (s, _) = l.accept()?;
                let _ = s.set_nodelay(true);
                Ok(Arc::new(Tcp(s)))
            }
            Listener::Unix(s) => {
                // SAFETY: a listening socket; the peer address is not wanted.
                let c = unsafe { ws::accept(*s, std::ptr::null_mut(), std::ptr::null_mut()) };
                if c == ws::INVALID_SOCKET {
                    return Err(io::Error::last_os_error());
                }
                Ok(Arc::new(Unix(c)))
            }
        }
    }
}
