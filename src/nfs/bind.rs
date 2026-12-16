//! A TCP connection from a chosen local port, which the standard library does not offer.

use std::net::{SocketAddr, TcpStream};
use std::os::windows::io::FromRawSocket;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, IN_ADDR, IN_ADDR_0, IN6_ADDR, IN6_ADDR_0, INVALID_SOCKET, IPPROTO_TCP,
    SOCK_STREAM, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_IN6_0, WSADATA, WSAGetLastError,
    WSAStartup, bind, closesocket, connect as ws_connect, socket,
};

/// The structure of either family.
#[repr(C)]
union Address {
    v4: SOCKADDR_IN,
    v6: SOCKADDR_IN6,
}

fn address(a: SocketAddr) -> (Address, i32) {
    match a {
        SocketAddr::V4(a) => {
            let v4 = SOCKADDR_IN {
                sin_family: AF_INET,
                sin_port: a.port().to_be(),
                sin_addr: IN_ADDR {
                    S_un: IN_ADDR_0 {
                        S_addr: u32::from_ne_bytes(a.ip().octets()),
                    },
                },
                sin_zero: [0; 8],
            };
            (Address { v4 }, size_of::<SOCKADDR_IN>() as i32)
        }
        SocketAddr::V6(a) => {
            let v6 = SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_port: a.port().to_be(),
                sin6_flowinfo: 0,
                sin6_addr: IN6_ADDR {
                    u: IN6_ADDR_0 {
                        Byte: a.ip().octets(),
                    },
                },
                Anonymous: SOCKADDR_IN6_0 {
                    sin6_scope_id: a.scope_id(),
                },
            };
            (Address { v6 }, size_of::<SOCKADDR_IN6>() as i32)
        }
    }
}

pub fn connect(from: SocketAddr, to: SocketAddr) -> std::io::Result<TcpStream> {
    let family = if to.is_ipv6() { AF_INET6 } else { AF_INET };
    let ((from, from_size), (to, to_size)) = (address(from), address(to));
    // SAFETY: a zeroed structure the call fills.
    let mut data: WSADATA = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointer; further calls only count.
    unsafe { WSAStartup(0x0202, &mut data) };
    // SAFETY: a new socket, closed below on failure or owned by the stream.
    unsafe {
        let s = socket(i32::from(family), SOCK_STREAM, IPPROTO_TCP);
        if s == INVALID_SOCKET {
            return Err(std::io::Error::from_raw_os_error(WSAGetLastError()));
        }
        if bind(s, (&raw const from).cast::<SOCKADDR>(), from_size) != 0
            || ws_connect(s, (&raw const to).cast::<SOCKADDR>(), to_size) != 0
        {
            let error = std::io::Error::from_raw_os_error(WSAGetLastError());
            closesocket(s);
            return Err(error);
        }
        Ok(TcpStream::from_raw_socket(s as u64))
    }
}
