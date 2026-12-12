//! `/etc/hosts` and `/etc/resolv.conf` generated when the guest's root lacks them, as a
//! container engine does: the guest resolves names with the machine's DNS servers.

use std::sync::OnceLock;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FIXED_INFO_W2KSP1, GetNetworkParams, IP_ADDR_STRING,
};

fn servers() -> Vec<String> {
    let mut size = 0u32;
    // SAFETY: with a null buffer, it only returns the required size.
    unsafe { GetNetworkParams(std::ptr::null_mut(), &mut size) };
    if size == 0 {
        return Vec::new();
    }
    // u64 for the struct's alignment.
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let info = buf.as_mut_ptr().cast::<FIXED_INFO_W2KSP1>();
    // SAFETY: buffer of the requested size.
    if unsafe { GetNetworkParams(info, &mut size) } != 0 {
        return Vec::new();
    }
    let mut output = Vec::new();
    // SAFETY: linked list filled in by the system inside `buf`.
    unsafe {
        let mut no: *const IP_ADDR_STRING = &(*info).DnsServerList;
        while !no.is_null() {
            let text: Vec<u8> = (*no)
                .IpAddress
                .String
                .iter()
                .map(|&c| c as u8)
                .take_while(|&c| c != 0)
                .collect();
            if !text.is_empty() {
                output.push(String::from_utf8_lossy(&text).into_owned());
            }
            no = (*no).Next;
        }
    }
    output
}

fn resolv() -> Vec<u8> {
    static TEXT: OnceLock<Vec<u8>> = OnceLock::new();
    TEXT.get_or_init(|| {
        // musl reads at most three.
        servers()
            .iter()
            .take(3)
            .map(|s| format!("nameserver {s}\n"))
            .collect::<String>()
            .into_bytes()
    })
    .clone()
}

/// Contents of a generated file, if the path is one of them.
pub fn generated(guest: &str) -> Option<Vec<u8>> {
    match guest {
        "/etc/hosts" => {
            Some(b"127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n".to_vec())
        }
        "/etc/resolv.conf" => Some(resolv()),
        _ => None,
    }
}
