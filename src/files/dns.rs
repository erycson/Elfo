//! Docker's embedded DNS server (127.0.0.11 on user-defined networks): the names of the
//! containers on the same networks are answered here, any other question goes on to the
//! machine's servers.

use super::etc;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

const A: u16 = 1;
const PTR: u16 = 12;
const AAAA: u16 = 28;
const CLASS_IN: u16 = 1;
/// How long the answer may be cached, as Docker says it.
const TTL: u32 = 600;
/// Response, recursion available.
const RESPONSE: u16 = 0x8080;
const SERVFAIL: u16 = 2;
/// Truncated: the question is to be asked again over TCP.
const TRUNCATED: u16 = 0x0200;
/// Largest answer over UDP without EDNS; over TCP, what the length prefix can say.
const UDP_LIMIT: usize = 512;
const TCP_LIMIT: usize = 65535;

pub enum Answer {
    Reply(Vec<u8>),
    Forward(IpAddr),
}

/// `ip` is one of the servers questions are forwarded to.
pub fn is_forwarder(ip: IpAddr) -> bool {
    etc::forwarders().contains(&ip)
}

/// The first question: its name (lower case, without the final dot), type, class and end.
fn question(m: &[u8]) -> Option<(String, u16, u16, usize)> {
    let mut at = 12;
    let mut name = String::new();
    loop {
        let n = usize::from(*m.get(at)?);
        at += 1;
        if n == 0 {
            break;
        }
        if n > 63 {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(m.get(at..at + n)?).to_ascii_lowercase());
        at += n;
    }
    let t = m.get(at..at + 4)?;
    Some((
        name,
        u16::from_be_bytes([t[0], t[1]]),
        u16::from_be_bytes([t[2], t[3]]),
        at + 4,
    ))
}

/// The address a PTR question asks about.
fn reverse(name: &str) -> Option<IpAddr> {
    if let Some(v4) = name.strip_suffix(".in-addr.arpa") {
        let parts: Vec<u8> = v4.split('.').filter_map(|p| p.parse().ok()).collect();
        let [d, c, b, a] = parts[..] else { return None };
        return Some(IpAddr::V4(Ipv4Addr::new(a, b, c, d)));
    }
    let v6 = name.strip_suffix(".ip6.arpa")?;
    let mut bits = 0u128;
    let mut n = 0;
    for digit in v6.split('.').rev() {
        bits = bits << 4 | u128::from_str_radix(digit, 16).ok()?;
        n += 1;
    }
    (n == 32).then(|| IpAddr::V6(Ipv6Addr::from(bits)))
}

fn encode_name(name: &str) -> Vec<u8> {
    let mut v = Vec::new();
    for label in name.split('.') {
        v.push(label.len().min(63) as u8);
        v.extend_from_slice(&label.as_bytes()[..label.len().min(63)]);
    }
    v.push(0);
    v
}

/// The reply with `records` (type, data) to a question that ends at `end`.
fn reply(query: &[u8], end: usize, code: u16, records: &[(u16, Vec<u8>)], limit: usize) -> Vec<u8> {
    let flags = u16::from_be_bytes([query[2], query[3]]) & 0x7900 | RESPONSE | code;
    let mut m = query[..2].to_vec();
    m.extend_from_slice(&flags.to_be_bytes());
    m.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]);
    m.extend_from_slice(&query[12..end]);
    let mut count = 0u16;
    for (kind, data) in records {
        if m.len() + 12 + data.len() > limit {
            m[2] |= (TRUNCATED >> 8) as u8;
            break;
        }
        // The name, as a pointer to the question's.
        m.extend_from_slice(&[0xc0, 12]);
        m.extend_from_slice(&kind.to_be_bytes());
        m.extend_from_slice(&CLASS_IN.to_be_bytes());
        m.extend_from_slice(&TTL.to_be_bytes());
        m.extend_from_slice(&(data.len() as u16).to_be_bytes());
        m.extend_from_slice(data);
        count += 1;
    }
    m[6..8].copy_from_slice(&count.to_be_bytes());
    m
}

/// The answer to `query`, asked from an IPv6 socket or not.
pub fn answer(query: &[u8], six: bool) -> Answer {
    answer_within(query, six, UDP_LIMIT)
}

/// The questions of one TCP connection, each after its length.
pub fn serve(mut stream: std::net::TcpStream, six: bool) {
    loop {
        let mut length = [0u8; 2];
        if stream.read_exact(&mut length).is_err() {
            return;
        }
        let mut query = vec![0u8; usize::from(u16::from_be_bytes(length))];
        if stream.read_exact(&mut query).is_err() {
            return;
        }
        let reply = match answer_within(&query, six, TCP_LIMIT) {
            Answer::Reply(r) => r,
            Answer::Forward(server) => match forward(&query, server) {
                Some(r) => r,
                None => return,
            },
        };
        let mut message = (reply.len() as u16).to_be_bytes().to_vec();
        message.extend_from_slice(&reply);
        if stream.write_all(&message).is_err() {
            return;
        }
    }
}

/// Asks `server` over TCP.
fn forward(query: &[u8], server: IpAddr) -> Option<Vec<u8>> {
    let wait = std::time::Duration::from_secs(4);
    let mut s = std::net::TcpStream::connect_timeout(&(server, 53).into(), wait).ok()?;
    s.set_read_timeout(Some(wait)).ok()?;
    let mut message = (query.len() as u16).to_be_bytes().to_vec();
    message.extend_from_slice(query);
    s.write_all(&message).ok()?;
    let mut length = [0u8; 2];
    s.read_exact(&mut length).ok()?;
    let mut reply = vec![0u8; usize::from(u16::from_be_bytes(length))];
    s.read_exact(&mut reply).ok()?;
    Some(reply)
}

fn answer_within(query: &[u8], six: bool, limit: usize) -> Answer {
    let Some((name, kind, class, end)) = question(query) else {
        // Not a question we can read: the server says it failed.
        let mut m = query.to_vec();
        m.resize(12, 0);
        m[2..4].copy_from_slice(&(RESPONSE | SERVFAIL).to_be_bytes());
        m[4..12].fill(0);
        return Answer::Reply(m);
    };
    if class == CLASS_IN {
        let mut names = etc::names();
        // A name not heard of may be a container that just started.
        let asked = if kind == PTR { reverse(&name) } else { None };
        if !names
            .iter()
            .any(|(h, a)| h.eq_ignore_ascii_case(&name) || asked == Some(*a))
        {
            etc::reload();
            names = etc::names();
        }
        if kind == PTR {
            if let Some(ip) = reverse(&name)
                && let Some((h, _)) = names.iter().find(|(_, a)| *a == ip)
            {
                return Answer::Reply(reply(query, end, 0, &[(PTR, encode_name(h))], limit));
            }
        } else {
            let found: Vec<IpAddr> = names
                .iter()
                .filter(|(h, _)| h.eq_ignore_ascii_case(&name))
                .map(|(_, a)| *a)
                .collect();
            // A container's name is ours even for the types it has no record of.
            if !found.is_empty() {
                let records: Vec<(u16, Vec<u8>)> = found
                    .iter()
                    .filter_map(|a| match a {
                        IpAddr::V4(a) if kind == A => Some((A, a.octets().to_vec())),
                        IpAddr::V6(a) if kind == AAAA => Some((AAAA, a.octets().to_vec())),
                        _ => None,
                    })
                    .collect();
                return Answer::Reply(reply(query, end, 0, &records, limit));
            }
        }
    }
    let server = etc::forwarders()
        .into_iter()
        .find(|s| six || s.is_ipv4())
        .filter(|_| !crate::ports::is_closed());
    match server {
        Some(s) => Answer::Forward(s),
        None => Answer::Reply(reply(query, end, SERVFAIL, &[], limit)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions() {
        let mut q = vec![0, 7, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        q.extend_from_slice(&encode_name("Web.Test"));
        q.extend_from_slice(&[0, 1, 0, 1]);
        let (name, kind, class, end) = question(&q).expect("question");
        assert_eq!(
            (name.as_str(), kind, class, end),
            ("web.test", 1, 1, q.len())
        );
        let r = reply(&q, end, 0, &[(A, vec![10, 0, 0, 2])], UDP_LIMIT);
        assert_eq!(r[..4], [0, 7, 0x81, 0x80]);
        assert_eq!(r[r.len() - 4..], [10, 0, 0, 2]);
        let many = vec![(A, vec![10, 0, 0, 2]); 40];
        let short = reply(&q, end, 0, &many, UDP_LIMIT);
        assert!(short.len() <= UDP_LIMIT && short[2] & 2 != 0);
        assert_eq!(reply(&q, end, 0, &many, TCP_LIMIT)[2] & 2, 0);
        assert_eq!(
            reverse("2.0.0.10.in-addr.arpa"),
            Some("10.0.0.2".parse().unwrap())
        );
    }
}
