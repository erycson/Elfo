//! `accept` on a host socket, with an event of the loader.
//!
//! Winsock's own `accept` waits on an event it keeps per thread whenever another process takes the
//! connection first, and that event does not survive a fork (see [`afd::ThreadEvent`]). `AcceptEx`
//! is given everything it uses, so nothing of the parent is left in it.

use super::{error, raw, translate};
use crate::afd;
use crate::sys::errno::{EAGAIN, ECONNRESET, ENOTCONN, EOPNOTSUPP};
use std::ptr::null_mut;
use std::sync::OnceLock;
use windows_sys::Win32::Networking::WinSock as ws;
use windows_sys::Win32::System::IO::{CancelIoEx, OVERLAPPED};

/// Room for one address: the largest `sockaddr` and the 16 bytes `AcceptEx` asks for.
const ROOM: usize = size_of::<ws::SOCKADDR_STORAGE>() + 16;

/// Takes a connection already waiting on `listener`: its socket, not blocking, and the address of
/// the caller. `-EAGAIN` if there is none.
pub fn accept(listener: ws::SOCKET) -> Result<(ws::SOCKET, Vec<u8>), i64> {
    // One that was reset while it waited does not count, and there may be another behind it.
    for _ in 0..64 {
        let watch = afd::Watch {
            socket: listener,
            events: afd::ACCEPT,
        };
        // If it cannot be asked, `AcceptEx` tells why.
        if afd::ready(&[watch]).is_some_and(|r| r.is_empty()) {
            break;
        }
        match take(listener) {
            Err(e) if e == -ECONNRESET || e == -ENOTCONN => {}
            r => return r,
        }
    }
    Err(-EAGAIN)
}

fn take(listener: ws::SOCKET) -> Result<(ws::SOCKET, Vec<u8>), i64> {
    let new = raw(family(listener)?, ws::SOCK_STREAM)?;
    let from = fill(listener, new).inspect_err(|_| {
        // SAFETY: made here.
        unsafe { ws::closesocket(new) };
    })?;
    Ok((new, from))
}

/// The address family `s` was made with.
fn family(s: ws::SOCKET) -> Result<i32, i64> {
    // SAFETY: plain data, filled in by the call, which gets its size.
    unsafe {
        let mut info: ws::WSAPROTOCOL_INFOW = std::mem::zeroed();
        let mut size = size_of_val(&info) as i32;
        let to = (&raw mut info).cast();
        if ws::getsockopt(s, ws::SOL_SOCKET, ws::SO_PROTOCOL_INFOW, to, &mut size) != 0 {
            return Err(error());
        }
        Ok(info.iAddressFamily)
    }
}

/// `AcceptEx` and `GetAcceptExSockaddrs`, asked of Winsock: linked, they would load `mswsock.dll`
/// in every process.
struct Extensions {
    accept: ws::LPFN_ACCEPTEX,
    addresses: ws::LPFN_GETACCEPTEXSOCKADDRS,
}

fn extensions(s: ws::SOCKET) -> Result<&'static Extensions, i64> {
    static KNOWN: OnceLock<Extensions> = OnceLock::new();
    if let Some(known) = KNOWN.get() {
        return Ok(known);
    }
    let ask = |id: windows_sys::core::GUID| {
        let mut at = 0usize;
        let mut n = 0;
        // SAFETY: input and output of the sizes given, no overlapped structure.
        let r = unsafe {
            ws::WSAIoctl(
                s,
                ws::SIO_GET_EXTENSION_FUNCTION_POINTER,
                (&raw const id).cast(),
                size_of_val(&id) as u32,
                (&raw mut at).cast(),
                size_of_val(&at) as u32,
                &mut n,
                null_mut(),
                None,
            )
        };
        if r != 0 || at == 0 {
            return Err(error());
        }
        Ok(at)
    };
    let (accept, addresses) = (
        ask(ws::WSAID_ACCEPTEX)?,
        ask(ws::WSAID_GETACCEPTEXSOCKADDRS)?,
    );
    // SAFETY: the functions of these two identifiers have these signatures.
    let found = unsafe {
        Extensions {
            accept: std::mem::transmute::<usize, ws::LPFN_ACCEPTEX>(accept),
            addresses: std::mem::transmute::<usize, ws::LPFN_GETACCEPTEXSOCKADDRS>(addresses),
        }
    };
    Ok(KNOWN.get_or_init(|| found))
}

/// Connects `new` to whoever waits on `listener`.
fn fill(listener: ws::SOCKET, new: ws::SOCKET) -> Result<Vec<u8>, i64> {
    let winsock = extensions(listener)?;
    let (Some(accept), Some(split)) = (winsock.accept, winsock.addresses) else {
        return Err(-EOPNOTSUPP);
    };
    let mut addresses = [0u64; 2 * ROOM / 8];
    let mut n = 0;
    // SAFETY: the buffer, the request and the event outlive the call: it is only left once the
    // kernel is done with them.
    unsafe {
        let mut request: OVERLAPPED = std::mem::zeroed();
        request.hEvent = afd::event();
        let to = addresses.as_mut_ptr().cast();
        let (each, asked) = (ROOM as u32, &raw mut request);
        if accept(listener, new, to, 0, each, each, &mut n, asked) == 0 {
            let e = ws::WSAGetLastError();
            if e != ws::WSA_IO_PENDING {
                return Err(translate(e));
            }
            // Another process took it. The cancelling may also come late, and find it done.
            CancelIoEx(listener as _, asked);
            let mut flags = 0;
            if ws::WSAGetOverlappedResult(listener, asked, &mut n, 1, &mut flags) == 0 {
                return Err(match ws::WSAGetLastError() {
                    ws::WSA_OPERATION_ABORTED => -EAGAIN,
                    e => translate(e),
                });
            }
        }
        // Without this the new socket has no addresses and cannot be shut down.
        let of = (&raw const listener).cast();
        let size = size_of_val(&listener) as i32;
        if ws::setsockopt(new, ws::SOL_SOCKET, ws::SO_UPDATE_ACCEPT_CONTEXT, of, size) != 0 {
            return Err(error());
        }
        let (mut local, mut remote) = (null_mut(), null_mut());
        let (mut local_size, mut size) = (0, 0);
        split(
            addresses.as_ptr().cast(),
            0,
            each,
            each,
            &mut local,
            &mut local_size,
            &mut remote,
            &mut size,
        );
        if remote.is_null() || size <= 0 {
            return Ok(Vec::new());
        }
        let from = std::slice::from_raw_parts(remote.cast::<u8>(), size as usize);
        Ok(from.to_vec())
    }
}
