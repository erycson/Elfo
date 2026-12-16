//! Header compression of HTTP/2 (RFC 7541): a full decoder, and an encoder that only writes
//! literals, which every peer accepts.

use std::collections::VecDeque;
use std::io;

const STATIC: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

/// Bits of the Huffman code of each byte. The code is canonical, so the lengths are all of it.
#[rustfmt::skip]
const LENGTHS: [u8; 256] = [
    13,23,28,28,28,28,28,28,28,24,30,28,28,30,28,28,28,28,28,28,28,28,30,28,28,28,28,28,28,28,28,28,
    6,10,10,12,13,6,8,11,10,10,8,11,8,6,6,6,5,5,5,6,6,6,6,6,6,6,7,8,15,6,12,10,
    13,6,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,8,7,8,13,19,13,14,6,
    15,5,6,5,6,5,6,6,6,5,7,7,6,6,6,5,6,7,6,5,5,6,7,7,7,7,7,15,11,14,13,28,
    20,22,20,20,22,22,22,23,22,23,23,23,23,23,24,23,24,24,22,23,24,23,23,23,23,21,22,23,22,23,23,24,
    22,21,20,22,22,23,23,21,23,22,22,24,21,22,23,23,21,21,22,21,23,22,23,23,20,22,22,22,23,22,22,23,
    26,26,20,19,22,23,22,25,26,26,26,27,27,26,24,25,19,21,26,27,27,26,27,24,21,21,26,26,28,27,27,27,
    20,24,20,21,22,21,21,23,22,22,25,25,24,24,26,23,26,27,26,26,27,27,27,27,27,28,27,27,27,27,27,26,
];

fn bad() -> io::Error {
    io::Error::other("invalid header block")
}

fn huffman(data: &[u8]) -> io::Result<Vec<u8>> {
    // Symbols by (length, value); the codes of one length are consecutive.
    let mut order: Vec<(u8, u8)> = (0..=255u8).map(|s| (LENGTHS[s as usize], s)).collect();
    order.sort_unstable();
    let mut first = [(0u32, 0usize, 0u32); 31]; // (first code, index in `order`, count)
    let (mut code, mut at) = (0u32, 0usize);
    for len in 1..=30u8 {
        code <<= 1;
        let count = order[at..].iter().take_while(|x| x.0 == len).count();
        first[len as usize] = (code, at, count as u32);
        code += count as u32;
        at += count;
    }
    let mut out = Vec::with_capacity(data.len() * 8 / 5);
    let (mut current, mut len) = (0u32, 0usize);
    for byte in data {
        for bit in (0..8).rev() {
            current = (current << 1) | u32::from((byte >> bit) & 1);
            len += 1;
            if len > 30 {
                return Err(bad());
            }
            let (low, index, count) = first[len];
            if current >= low && current - low < count {
                out.push(order[index + (current - low) as usize].1);
                current = 0;
                len = 0;
            }
        }
    }
    // What is left is padding: the start of the end-of-string code.
    if len > 7 || current != (1u32 << len) - 1 {
        return Err(bad());
    }
    Ok(out)
}

fn integer(data: &[u8], at: &mut usize, prefix: u8) -> io::Result<usize> {
    let mask = ((1u16 << prefix) - 1) as u8;
    let mut value = usize::from(*data.get(*at).ok_or_else(bad)? & mask);
    *at += 1;
    if value < usize::from(mask) {
        return Ok(value);
    }
    let mut shift = 0;
    loop {
        let b = *data.get(*at).ok_or_else(bad)?;
        *at += 1;
        value += usize::from(b & 0x7f) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            return Ok(value);
        }
        if shift > 28 {
            return Err(bad());
        }
    }
}

fn string(data: &[u8], at: &mut usize) -> io::Result<String> {
    let coded = *data.get(*at).ok_or_else(bad)? & 0x80 != 0;
    let len = integer(data, at, 7)?;
    let end = at.checked_add(len).ok_or_else(bad)?;
    let raw = data.get(*at..end).ok_or_else(bad)?;
    *at = end;
    let bytes = if coded { huffman(raw)? } else { raw.to_vec() };
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub type Headers = Vec<(String, String)>;

/// The decoding side of one direction of a connection.
pub struct Decoder {
    table: VecDeque<(String, String)>,
    size: usize,
    max: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Decoder {
            table: VecDeque::new(),
            size: 0,
            max: 4096,
        }
    }
}

impl Decoder {
    fn entry(&self, index: usize) -> io::Result<(String, String)> {
        if index == 0 {
            return Err(bad());
        }
        if let Some((k, v)) = STATIC.get(index - 1) {
            return Ok(((*k).to_string(), (*v).to_string()));
        }
        self.table
            .get(index - 1 - STATIC.len())
            .cloned()
            .ok_or_else(bad)
    }

    fn shrink(&mut self) {
        while self.size > self.max {
            let Some((k, v)) = self.table.pop_back() else {
                break;
            };
            self.size -= k.len() + v.len() + 32;
        }
    }

    pub fn decode(&mut self, block: &[u8]) -> io::Result<Headers> {
        let mut at = 0;
        let mut out = Vec::new();
        while at < block.len() {
            let b = block[at];
            if b & 0x80 != 0 {
                let i = integer(block, &mut at, 7)?;
                out.push(self.entry(i)?);
                continue;
            }
            if b & 0xe0 == 0x20 {
                self.max = integer(block, &mut at, 5)?.min(4096);
                self.shrink();
                continue;
            }
            // A literal: added to the table (01), not added (0000) or never (0001).
            let add = b & 0x40 != 0;
            let i = integer(block, &mut at, if add { 6 } else { 4 })?;
            let name = if i == 0 {
                string(block, &mut at)?
            } else {
                self.entry(i)?.0
            };
            let value = string(block, &mut at)?;
            if add {
                self.size += name.len() + value.len() + 32;
                self.table.push_front((name.clone(), value.clone()));
                self.shrink();
            }
            out.push((name, value));
        }
        Ok(out)
    }
}

fn put_integer(out: &mut Vec<u8>, mut value: usize) {
    // Always a 7-bit prefix with the Huffman bit clear: the only use is string lengths.
    if value < 127 {
        out.push(value as u8);
        return;
    }
    out.push(127);
    value -= 127;
    while value >= 128 {
        out.push((value % 128) as u8 | 0x80);
        value /= 128;
    }
    out.push(value as u8);
}

/// Literals without indexing: the peer keeps no state for them.
pub fn encode(headers: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in headers {
        out.push(0);
        put_integer(&mut out, name.len());
        out.extend_from_slice(name.as_bytes());
        put_integer(&mut out, value.len());
        out.extend_from_slice(value.as_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The requests of the RFC's appendix C.4, Huffman coded and sharing one table.
    #[test]
    fn decodes_the_examples_of_the_rfc() {
        let mut d = Decoder::default();
        let first = [
            0x82, 0x86, 0x84, 0x41, 0x8c, 0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab,
            0x90, 0xf4, 0xff,
        ];
        let h = d.decode(&first).unwrap();
        assert_eq!(
            h[3],
            (":authority".to_string(), "www.example.com".to_string())
        );
        let second = [
            0x82, 0x86, 0x84, 0xbe, 0x58, 0x86, 0xa8, 0xeb, 0x10, 0x64, 0x9c, 0xbf,
        ];
        let h = d.decode(&second).unwrap();
        assert_eq!(h[3].1, "www.example.com");
        assert_eq!(h[4], ("cache-control".to_string(), "no-cache".to_string()));
    }

    #[test]
    fn what_is_encoded_decodes() {
        let long = "x".repeat(300);
        let block = encode(&[(":status", "200"), ("k", &long)]);
        let h = Decoder::default().decode(&block).unwrap();
        assert_eq!(h[0].1, "200");
        assert_eq!(h[1].1, long);
    }
}
