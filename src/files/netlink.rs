//! Interfaces de rede para o convidado: `AF_NETLINK` (NETLINK_ROUTE) e os ioctls `SIOCGIF*`.
//!
//! O convidado vê o que um Linux mostraria: `lo` com índice 1 e as placas ativas do host como
//! `eth0`, `eth1`... Os nomes e índices do Windows não aparecem.

use std::ffi::c_void;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IP_ADAPTER_ADDRESSES_LH,
};

const IFF_UP: u32 = 0x1;
const IFF_BROADCAST: u32 = 0x2;
const IFF_LOOPBACK: u32 = 0x8;
const IFF_RUNNING: u32 = 0x40;
const IFF_MULTICAST: u32 = 0x1000;

pub const AF_NETLINK: u16 = 16;

#[derive(Clone)]
pub struct Interface {
    pub nome: String,
    pub indice: u32,
    pub mac: [u8; 6],
    pub mtu: u32,
    pub flags: u32,
    pub v4: Vec<([u8; 4], u8)>,
    pub v6: Vec<([u8; 16], u8)>,
}

fn mascara(prefixo: u8) -> [u8; 4] {
    (u32::MAX
        .checked_shl(32 - u32::from(prefixo.min(32)))
        .unwrap_or(0))
    .to_be_bytes()
}

fn difusao(a: [u8; 4], prefixo: u8) -> [u8; 4] {
    let m = u32::from_be_bytes(mascara(prefixo));
    (u32::from_be_bytes(a) | !m).to_be_bytes()
}

/// As interfaces como o Linux as numeraria: `lo` primeiro, depois as placas ativas.
pub fn interfaces() -> Vec<Interface> {
    let mut v = vec![Interface {
        nome: "lo".into(),
        indice: 1,
        mac: [0; 6],
        mtu: 65536,
        flags: IFF_UP | IFF_LOOPBACK | IFF_RUNNING,
        v4: vec![([127, 0, 0, 1], 8)],
        v6: vec![([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1], 128)],
    }];
    let mut tam = 16384u32;
    let mut buf: Vec<u64> = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    for _ in 0..4 {
        buf.resize(tam as usize / 8 + 1, 0);
        // SAFETY: buffer de `tam` bytes alinhado em 8.
        let r = unsafe {
            GetAdaptersAddresses(
                0,
                flags,
                std::ptr::null::<c_void>(),
                buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut tam,
            )
        };
        if r == 0 {
            break;
        }
        if r != 111 {
            return v;
        }
    }
    let mut p = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    let mut n = 0;
    // SAFETY: lista encadeada preenchida por GetAdaptersAddresses dentro de `buf`.
    unsafe {
        while !p.is_null() {
            let a = &*p;
            p = a.Next;
            // 24 = loopback de software, 131 = túnel; 1 = operacional.
            if a.OperStatus != 1 || a.IfType == 24 || a.IfType == 131 {
                continue;
            }
            let mut i = Interface {
                nome: format!("eth{n}"),
                indice: 2 + n,
                mac: [0; 6],
                mtu: a.Mtu.min(65536),
                flags: IFF_UP | IFF_BROADCAST | IFF_RUNNING | IFF_MULTICAST,
                v4: Vec::new(),
                v6: Vec::new(),
            };
            let m = (a.PhysicalAddressLength as usize).min(6);
            i.mac[..m].copy_from_slice(&a.PhysicalAddress[..m]);
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                let e = &*u;
                let sa = e.Address.lpSockaddr;
                if !sa.is_null() {
                    let f = u16::from_le_bytes([*sa.cast::<u8>(), *sa.cast::<u8>().add(1)]);
                    let b = std::slice::from_raw_parts(sa.cast::<u8>(), 28);
                    if f == 2 {
                        i.v4.push((b[4..8].try_into().expect("4 bytes"), e.OnLinkPrefixLength));
                    } else if f == 23 {
                        i.v6.push((b[8..24].try_into().expect("16 bytes"), e.OnLinkPrefixLength));
                    }
                }
                u = e.Next;
            }
            n += 1;
            v.push(i);
        }
    }
    v
}

// ----------------------------------------------------------------------------------------------
// Netlink

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const RTM_NEWLINK: u16 = 16;
const RTM_GETLINK: u16 = 18;
const RTM_NEWADDR: u16 = 20;
const RTM_GETADDR: u16 = 22;
const RTM_GETROUTE: u16 = 26;
const NLM_F_MULTI: u16 = 2;
const NLM_F_DUMP: u16 = 0x300;
/// Cada datagrama de resposta cabe no buffer que os programas costumam usar.
const MAIOR_RESPOSTA: usize = 3800;

fn alinha(n: usize) -> usize {
    (n + 3) & !3
}

fn atributo(m: &mut Vec<u8>, tipo: u16, dados: &[u8]) {
    m.extend_from_slice(&((4 + dados.len()) as u16).to_le_bytes());
    m.extend_from_slice(&tipo.to_le_bytes());
    m.extend_from_slice(dados);
    m.resize(alinha(m.len()), 0);
}

fn mensagem(tipo: u16, flags: u16, seq: u32, pid: u32, corpo: &[u8]) -> Vec<u8> {
    let mut m = ((16 + corpo.len()) as u32).to_le_bytes().to_vec();
    m.extend_from_slice(&tipo.to_le_bytes());
    m.extend_from_slice(&flags.to_le_bytes());
    m.extend_from_slice(&seq.to_le_bytes());
    m.extend_from_slice(&pid.to_le_bytes());
    m.extend_from_slice(corpo);
    m.resize(alinha(m.len()), 0);
    m
}

fn nome_c(s: &str) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    v
}

fn novo_link(i: &Interface, seq: u32, pid: u32, flags: u16) -> Vec<u8> {
    let mut c = vec![0u8, 0];
    c.extend_from_slice(&(if i.indice == 1 { 772u16 } else { 1 }).to_le_bytes());
    c.extend_from_slice(&(i.indice as i32).to_le_bytes());
    c.extend_from_slice(&i.flags.to_le_bytes());
    c.extend_from_slice(&u32::MAX.to_le_bytes());
    atributo(&mut c, 3, &nome_c(&i.nome));
    atributo(&mut c, 4, &i.mtu.to_le_bytes());
    atributo(&mut c, 13, &1000u32.to_le_bytes());
    atributo(&mut c, 16, &[if i.indice == 1 { 0 } else { 6 }]);
    atributo(&mut c, 1, &i.mac);
    atributo(&mut c, 2, &if i.indice == 1 { [0; 6] } else { [0xff; 6] });
    mensagem(RTM_NEWLINK, flags, seq, pid, &c)
}

fn novo_endereco(
    i: &Interface,
    familia: u8,
    end: &[u8],
    prefixo: u8,
    seq: u32,
    pid: u32,
) -> Vec<u8> {
    let escopo = if i.indice == 1 { 254u8 } else { 0 };
    let mut c = vec![familia, prefixo, 0, escopo];
    c.extend_from_slice(&i.indice.to_le_bytes());
    atributo(&mut c, 1, end);
    atributo(&mut c, 2, end);
    atributo(&mut c, 3, &nome_c(&i.nome));
    if familia == 2 && i.indice != 1 {
        let a: [u8; 4] = end.try_into().expect("4 bytes");
        atributo(&mut c, 4, &difusao(a, prefixo));
    }
    mensagem(RTM_NEWADDR, NLM_F_MULTI, seq, pid, &c)
}

/// Junta mensagens em datagramas que cabem no buffer do leitor.
fn empacota(msgs: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut saida: Vec<Vec<u8>> = Vec::new();
    for m in msgs {
        match saida.last_mut() {
            Some(u) if u.len() + m.len() <= MAIOR_RESPOSTA => u.extend_from_slice(&m),
            _ => saida.push(m),
        }
    }
    saida
}

fn erro(seq: u32, pid: u32, e: i32, pedido: &[u8]) -> Vec<u8> {
    let mut c = (-e).to_le_bytes().to_vec();
    c.extend_from_slice(&pedido[..16.min(pedido.len())]);
    mensagem(NLMSG_ERROR, 0, seq, pid, &c)
}

fn procura_atributo(mut a: &[u8], tipo: u16) -> Option<&[u8]> {
    while a.len() >= 4 {
        let len = u16::from_le_bytes([a[0], a[1]]) as usize;
        if len < 4 || len > a.len() {
            return None;
        }
        if u16::from_le_bytes([a[2], a[3]]) & 0x3fff == tipo {
            return Some(&a[4..len]);
        }
        a = &a[alinha(len).min(a.len())..];
    }
    None
}

/// Responde ao que um programa escreveu num socket NETLINK_ROUTE; cada item é um datagrama.
pub fn responde(pedido: &[u8], pid: u32) -> Vec<Vec<u8>> {
    let todas = interfaces();
    let mut saida = Vec::new();
    let mut resto = pedido;
    while resto.len() >= 16 {
        let len = u32::from_le_bytes(resto[..4].try_into().expect("4 bytes")) as usize;
        if len < 16 || len > resto.len() {
            break;
        }
        let m = &resto[..len];
        resto = &resto[alinha(len).min(resto.len())..];
        let tipo = u16::from_le_bytes([m[4], m[5]]);
        let flags = u16::from_le_bytes([m[6], m[7]]);
        let seq = u32::from_le_bytes(m[8..12].try_into().expect("4 bytes"));
        let corpo = &m[16..];
        let mut r: Vec<Vec<u8>> = Vec::new();
        let dump = flags & NLM_F_DUMP == NLM_F_DUMP;
        match tipo {
            RTM_GETLINK if dump => {
                r.extend(todas.iter().map(|i| novo_link(i, seq, pid, NLM_F_MULTI)));
            }
            RTM_GETLINK => {
                let indice = corpo
                    .get(4..8)
                    .map_or(0, |b| i32::from_le_bytes(b.try_into().expect("4 bytes")));
                let nome = corpo
                    .get(16..)
                    .and_then(|a| procura_atributo(a, 3))
                    .map(|n| {
                        String::from_utf8_lossy(n.strip_suffix(&[0]).unwrap_or(n)).into_owned()
                    });
                match todas
                    .iter()
                    .find(|i| i.indice as i32 == indice || nome.as_deref() == Some(i.nome.as_str()))
                {
                    Some(i) => r.push(novo_link(i, seq, pid, 0)),
                    None => {
                        saida.push(erro(seq, pid, 19, m));
                        continue;
                    }
                }
            }
            RTM_GETADDR => {
                let familia = corpo.first().copied().unwrap_or(0);
                for i in &todas {
                    if familia == 0 || familia == 2 {
                        for (a, p) in &i.v4 {
                            r.push(novo_endereco(i, 2, a, *p, seq, pid));
                        }
                    }
                    if familia == 0 || familia == 10 {
                        for (a, p) in &i.v6 {
                            r.push(novo_endereco(i, 10, a, *p, seq, pid));
                        }
                    }
                }
            }
            // Sem tabela de rotas: o despejo vem vazio.
            RTM_GETROUTE if dump => {}
            _ => {
                saida.push(erro(seq, pid, 95, m));
                continue;
            }
        }
        if dump {
            r.push(mensagem(
                NLMSG_DONE,
                NLM_F_MULTI,
                seq,
                pid,
                &0i32.to_le_bytes(),
            ));
        }
        saida.extend(empacota(r));
    }
    saida
}

/// `sockaddr_nl` com o pid dado.
pub fn endereco(pid: u32) -> Vec<u8> {
    let mut e = AF_NETLINK.to_le_bytes().to_vec();
    e.extend_from_slice(&[0, 0]);
    e.extend_from_slice(&pid.to_le_bytes());
    e.extend_from_slice(&0u32.to_le_bytes());
    e
}

// ----------------------------------------------------------------------------------------------
// ioctl

pub const SIOCGIFNAME: u64 = 0x8910;
pub const SIOCGIFCONF: u64 = 0x8912;
pub const SIOCGIFFLAGS: u64 = 0x8913;
pub const SIOCGIFADDR: u64 = 0x8915;
pub const SIOCGIFBRDADDR: u64 = 0x8919;
pub const SIOCGIFNETMASK: u64 = 0x891b;
pub const SIOCGIFMETRIC: u64 = 0x891d;
pub const SIOCGIFMTU: u64 = 0x8921;
pub const SIOCGIFHWADDR: u64 = 0x8927;
pub const SIOCGIFINDEX: u64 = 0x8933;
pub const SIOCGIFTXQLEN: u64 = 0x8942;

pub fn e_pedido_de_interface(pedido: u64) -> bool {
    matches!(
        pedido,
        SIOCGIFNAME
            | SIOCGIFCONF
            | SIOCGIFFLAGS
            | SIOCGIFADDR
            | SIOCGIFBRDADDR
            | SIOCGIFNETMASK
            | SIOCGIFMETRIC
            | SIOCGIFMTU
            | SIOCGIFHWADDR
            | SIOCGIFINDEX
            | SIOCGIFTXQLEN
    )
}

const TAM_IFREQ: usize = 40;

fn sockaddr_in(a: [u8; 4]) -> [u8; 16] {
    let mut s = [0u8; 16];
    s[..2].copy_from_slice(&2u16.to_le_bytes());
    s[4..8].copy_from_slice(&a);
    s
}

/// Os `SIOCGIF*` sobre a memória do convidado em `arg`. Devolve 0 ou -errno.
pub fn ioctl(pedido: u64, arg: u64) -> i64 {
    use crate::mem;
    const ENODEV: i64 = 19;
    const EADDRNOTAVAIL: i64 = 99;
    const EFAULT: i64 = 14;
    if arg == 0 {
        return -EFAULT;
    }
    let todas = interfaces();
    if pedido == SIOCGIFCONF {
        // struct ifconf { int ifc_len; char *ifc_buf; }
        // SAFETY: estrutura do convidado.
        let (cap, buf) = unsafe { (mem::read(arg, 4) as i32, mem::read(arg + 8, 8)) };
        let mut escrito = 0usize;
        for i in &todas {
            for (a, _) in &i.v4 {
                if buf != 0 && escrito + TAM_IFREQ <= cap.max(0) as usize {
                    let mut r = [0u8; TAM_IFREQ];
                    let n = i.nome.len().min(15);
                    r[..n].copy_from_slice(&i.nome.as_bytes()[..n]);
                    r[16..32].copy_from_slice(&sockaddr_in(*a));
                    // SAFETY: o convidado deu `cap` bytes em `buf`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            r.as_ptr(),
                            (buf as usize + escrito) as *mut u8,
                            TAM_IFREQ,
                        );
                    }
                    escrito += TAM_IFREQ;
                } else if buf == 0 {
                    escrito += TAM_IFREQ;
                }
            }
        }
        // SAFETY: campo do convidado.
        unsafe { mem::write(arg, 4, escrito as u64) };
        return 0;
    }
    // SAFETY: struct ifreq do convidado, 40 bytes.
    let req = unsafe { mem::slice(arg, TAM_IFREQ) }.to_vec();
    let achada = if pedido == SIOCGIFNAME {
        let ix = i32::from_le_bytes(req[16..20].try_into().expect("4 bytes"));
        todas.iter().find(|i| i.indice as i32 == ix)
    } else {
        let fim = req[..16].iter().position(|&b| b == 0).unwrap_or(16);
        let nome = String::from_utf8_lossy(&req[..fim]).into_owned();
        todas.iter().find(|i| i.nome == nome)
    };
    let Some(i) = achada else { return -ENODEV };
    let mut saida = [0u8; 24];
    match pedido {
        SIOCGIFNAME => {
            let n = i.nome.len().min(15);
            // SAFETY: nome no começo do ifreq.
            unsafe {
                std::ptr::copy_nonoverlapping(i.nome.as_ptr(), arg as *mut u8, n);
                *((arg as usize + n) as *mut u8) = 0;
            }
            return 0;
        }
        SIOCGIFINDEX => saida[..4].copy_from_slice(&(i.indice as i32).to_le_bytes()),
        SIOCGIFFLAGS => saida[..2].copy_from_slice(&(i.flags as u16).to_le_bytes()),
        SIOCGIFMTU => saida[..4].copy_from_slice(&i.mtu.to_le_bytes()),
        SIOCGIFMETRIC => {}
        SIOCGIFTXQLEN => saida[..4].copy_from_slice(&1000u32.to_le_bytes()),
        SIOCGIFHWADDR => {
            let arp: u16 = if i.indice == 1 { 772 } else { 1 };
            saida[..2].copy_from_slice(&arp.to_le_bytes());
            saida[2..8].copy_from_slice(&i.mac);
        }
        SIOCGIFADDR | SIOCGIFBRDADDR | SIOCGIFNETMASK => {
            let Some(&(a, p)) = i.v4.first() else {
                return -EADDRNOTAVAIL;
            };
            let v = match pedido {
                SIOCGIFADDR => a,
                SIOCGIFNETMASK => mascara(p),
                _ => difusao(a, p),
            };
            saida[..16].copy_from_slice(&sockaddr_in(v));
        }
        _ => return -25,
    }
    // SAFETY: a união do ifreq começa 16 bytes depois do nome.
    unsafe { std::ptr::copy_nonoverlapping(saida.as_ptr(), (arg + 16) as *mut u8, 24) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mascara_e_difusao() {
        assert_eq!(mascara(24), [255, 255, 255, 0]);
        assert_eq!(mascara(0), [0, 0, 0, 0]);
        assert_eq!(difusao([192, 168, 1, 5], 24), [192, 168, 1, 255]);
    }

    #[test]
    fn despeja_links_e_enderecos() {
        let pedido = mensagem(RTM_GETLINK, NLM_F_DUMP, 7, 0, &[0; 16]);
        let r = responde(&pedido, 99);
        let tudo: Vec<u8> = r.concat();
        // A última mensagem é o fim do despejo, com o mesmo seq.
        let n = tudo.len();
        assert_eq!(
            u16::from_le_bytes([tudo[n - 20 + 4], tudo[n - 20 + 5]]),
            NLMSG_DONE
        );
        let pedido = mensagem(RTM_GETADDR, NLM_F_DUMP, 8, 0, &[0; 8]);
        assert!(!responde(&pedido, 99).is_empty());
        // Uma interface inexistente devolve NLMSG_ERROR.
        let mut c = vec![0u8; 16];
        c[4..8].copy_from_slice(&999i32.to_le_bytes());
        let r = responde(&mensagem(RTM_GETLINK, 1, 9, 0, &c), 99);
        assert_eq!(u16::from_le_bytes([r[0][4], r[0][5]]), NLMSG_ERROR);
    }

    #[test]
    fn tem_loopback_primeiro() {
        let v = interfaces();
        assert_eq!(v[0].nome, "lo");
        assert_eq!(v[0].indice, 1);
        assert!(v.iter().all(|i| !i.nome.contains('{')));
    }
}
