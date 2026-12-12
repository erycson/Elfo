//! `/etc/hosts` e `/etc/resolv.conf` gerados quando a raiz do convidado não os tem, como faz um
//! motor de contêiner: o convidado resolve nomes com os servidores DNS da máquina.

use std::sync::OnceLock;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FIXED_INFO_W2KSP1, GetNetworkParams, IP_ADDR_STRING,
};

fn servers() -> Vec<String> {
    let mut size = 0u32;
    // SAFETY: com buffer nulo, só devolve o tamanho necessário.
    unsafe { GetNetworkParams(std::ptr::null_mut(), &mut size) };
    if size == 0 {
        return Vec::new();
    }
    // u64 para o alinhamento da struct.
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let info = buf.as_mut_ptr().cast::<FIXED_INFO_W2KSP1>();
    // SAFETY: buffer do tamanho pedido.
    if unsafe { GetNetworkParams(info, &mut size) } != 0 {
        return Vec::new();
    }
    let mut output = Vec::new();
    // SAFETY: lista ligada preenchida pelo sistema dentro de `buf`.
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
        // O musl lê no máximo três.
        servers()
            .iter()
            .take(3)
            .map(|s| format!("nameserver {s}\n"))
            .collect::<String>()
            .into_bytes()
    })
    .clone()
}

/// Conteúdo de um arquivo gerado, se o caminho for um deles.
pub fn generated(guest: &str) -> Option<Vec<u8>> {
    match guest {
        "/etc/hosts" => {
            Some(b"127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n".to_vec())
        }
        "/etc/resolv.conf" => Some(resolv()),
        _ => None,
    }
}
