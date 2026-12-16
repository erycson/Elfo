//! A TCP connection from a chosen local port, which the standard library does not offer.

use std::net::{SocketAddr, SocketAddrV4, TcpStream};
use std::os::windows::io::FromRawSocket;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IN_ADDR, IN_ADDR_0, INVALID_SOCKET, IPPROTO_TCP, SOCK_STREAM, SOCKADDR, SOCKADDR_IN,
    WSADATA, WSAGetLastError, WSAStartup, bind, closesocket, connect as ws_connect, socket,
};

fn address(a: SocketAddrV4) -> SOCKADDR_IN {
    SOCKADDR_IN {
        sin_family: AF_INET,
        sin_port: a.port().to_be(),
        sin_addr: IN_ADDR {
            S_un: IN_ADDR_0 {
                S_addr: u32::from_ne_bytes(a.ip().octets()),
            },
        },
        sin_zero: [0; 8],
    }
}

pub fn connect(from: SocketAddr, to: SocketAddrV4) -> std::io::Result<TcpStream> {
    let SocketAddr::V4(from) = from else {
        return Err(std::io::ErrorKind::Unsupported.into());
    };
    let (from, to) = (address(from), address(to));
    let size = size_of::<SOCKADDR_IN>() as i32;
    // SAFETY: a zeroed structure the call fills.
    let mut data: WSADATA = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointer; further calls only count.
    unsafe { WSAStartup(0x0202, &mut data) };
    // SAFETY: a new socket, closed below on failure or owned by the stream.
    unsafe {
        let s = socket(i32::from(AF_INET), SOCK_STREAM, IPPROTO_TCP);
        if s == INVALID_SOCKET {
            return Err(std::io::Error::from_raw_os_error(WSAGetLastError()));
        }
        if bind(s, (&raw const from).cast::<SOCKADDR>(), size) != 0
            || ws_connect(s, (&raw const to).cast::<SOCKADDR>(), size) != 0
        {
            let error = std::io::Error::from_raw_os_error(WSAGetLastError());
            closesocket(s);
            return Err(error);
        }
        Ok(TcpStream::from_raw_socket(s as u64))
    }
}
