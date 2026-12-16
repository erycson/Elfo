//! The parts of DER (X.690) that Kerberos messages use: definite lengths and one-byte tags.

pub const INTEGER: u8 = 0x02;
pub const BIT_STRING: u8 = 0x03;
pub const OCTET_STRING: u8 = 0x04;
pub const GENERALIZED_TIME: u8 = 0x18;
pub const GENERAL_STRING: u8 = 0x1B;
pub const SEQUENCE: u8 = 0x30;

/// `[APPLICATION n]`, constructed.
pub const fn application(n: u8) -> u8 {
    0x60 | n
}

/// The context tag `[n]`, constructed.
pub const fn context(n: u8) -> u8 {
    0xA0 | n
}

pub fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = content.len();
    if n < 128 {
        out.push(n as u8);
    } else {
        let bytes = n.to_be_bytes();
        let skip = bytes.iter().take_while(|&&b| b == 0).count();
        out.push(0x80 | (bytes.len() - skip) as u8);
        out.extend_from_slice(&bytes[skip..]);
    }
    out.extend_from_slice(content);
    out
}

pub fn integer(v: i64) -> Vec<u8> {
    let bytes = v.to_be_bytes();
    // The shortest two's complement form.
    let mut from = 0;
    while from < 7
        && (bytes[from] == 0 && bytes[from + 1] < 0x80
            || bytes[from] == 0xFF && bytes[from + 1] >= 0x80)
    {
        from += 1;
    }
    tlv(INTEGER, &bytes[from..])
}

pub fn octets(b: &[u8]) -> Vec<u8> {
    tlv(OCTET_STRING, b)
}

pub fn string(s: &str) -> Vec<u8> {
    tlv(GENERAL_STRING, s.as_bytes())
}

/// The 32 flags of Kerberos, the first one in the highest bit.
pub fn flags(v: u32) -> Vec<u8> {
    let mut content = vec![0];
    content.extend_from_slice(&v.to_be_bytes());
    tlv(BIT_STRING, &content)
}

pub fn sequence(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(SEQUENCE, &parts.concat())
}

/// `[n] value`, a field of a sequence.
pub fn field(n: u8, value: Vec<u8>) -> Vec<u8> {
    tlv(context(n), &value)
}

/// One value: its tag, its content and all of it as it was.
#[derive(Clone, Copy, Debug)]
pub struct Value<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    pub raw: &'a [u8],
}

/// Takes the first value off `data`.
pub fn read(data: &[u8]) -> Option<(Value<'_>, &[u8])> {
    let (&tag, rest) = data.split_first()?;
    let (&first, mut rest) = rest.split_first()?;
    let mut n = usize::from(first);
    if first >= 0x80 {
        let count = usize::from(first & 0x7F);
        if count == 0 || count > 4 || count > rest.len() {
            return None;
        }
        n = rest[..count]
            .iter()
            .fold(0, |n, &b| n << 8 | usize::from(b));
        rest = &rest[count..];
    }
    if n > rest.len() {
        return None;
    }
    let header = data.len() - rest.len();
    let value = Value {
        tag,
        content: &rest[..n],
        raw: &data[..header + n],
    };
    Some((value, &rest[n..]))
}

impl<'a> Value<'a> {
    /// The value that `data` is, which must have this tag.
    pub fn parse(data: &'a [u8], tag: u8) -> Option<Value<'a>> {
        read(data).map(|(v, _)| v).filter(|v| v.tag == tag)
    }

    /// The values inside.
    pub fn items(&self) -> Vec<Value<'a>> {
        let mut rest = self.content;
        std::iter::from_fn(|| {
            let (v, after) = read(rest)?;
            rest = after;
            Some(v)
        })
        .collect()
    }

    /// The value inside the field `[n]` of this sequence.
    pub fn get(&self, n: u8) -> Option<Value<'a>> {
        let field = self.items().into_iter().find(|v| v.tag == context(n))?;
        read(field.content).map(|(v, _)| v)
    }

    pub fn int(&self) -> Option<i64> {
        if self.tag != INTEGER || self.content.is_empty() || self.content.len() > 8 {
            return None;
        }
        let start = if self.content[0] >= 0x80 { -1 } else { 0 };
        Some(
            self.content
                .iter()
                .fold(start, |v, &b| v << 8 | i64::from(b)),
        )
    }

    pub fn text(&self) -> Option<&'a str> {
        std::str::from_utf8(self.content).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_and_lengths() {
        for (v, bytes) in [
            (0i64, &[2u8, 1, 0][..]),
            (127, &[2, 1, 127]),
            (128, &[2, 2, 0, 128]),
            (-1, &[2, 1, 255]),
            (-129, &[2, 2, 255, 127]),
        ] {
            assert_eq!(integer(v), bytes, "{v}");
            assert_eq!(Value::parse(bytes, INTEGER).and_then(|x| x.int()), Some(v));
        }
        let long = octets(&[7; 300]);
        assert_eq!(&long[..4], [4, 0x82, 1, 44]);
        let (v, rest) = read(&long).expect("a value");
        assert_eq!((v.content.len(), v.raw.len(), rest.len()), (300, 304, 0));
        assert!(read(&long[..100]).is_none());
    }

    #[test]
    fn fields_by_number() {
        let s = sequence(&[field(0, integer(5)), field(2, string("a"))]);
        let s = Value::parse(&s, SEQUENCE).expect("a sequence");
        assert_eq!(s.get(0).and_then(|v| v.int()), Some(5));
        assert_eq!(s.get(2).and_then(|v| v.text()), Some("a"));
        assert!(s.get(1).is_none());
    }
}
