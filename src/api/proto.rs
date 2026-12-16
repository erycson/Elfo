//! The wire format of Protocol Buffers, for the messages of BuildKit.

/// A message being written. Fields with the default value are left out, as in proto3.
#[derive(Default, Clone)]
pub struct Writer(pub Vec<u8>);

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

impl Writer {
    pub fn new() -> Writer {
        Writer::default()
    }

    pub fn uint(&mut self, field: u32, v: u64) -> &mut Self {
        if v != 0 {
            varint(&mut self.0, u64::from(field << 3));
            varint(&mut self.0, v);
        }
        self
    }

    /// Written even when empty: an element of a list, or a message that is there.
    pub fn item(&mut self, field: u32, v: &[u8]) -> &mut Self {
        varint(&mut self.0, u64::from((field << 3) | 2));
        varint(&mut self.0, v.len() as u64);
        self.0.extend_from_slice(v);
        self
    }

    pub fn bytes(&mut self, field: u32, v: &[u8]) -> &mut Self {
        if !v.is_empty() {
            self.item(field, v);
        }
        self
    }

    pub fn string(&mut self, field: u32, v: &str) -> &mut Self {
        self.bytes(field, v.as_bytes())
    }

    pub fn message(&mut self, field: u32, v: &Writer) -> &mut Self {
        self.item(field, &v.0)
    }

    /// An entry of a `map<string, string>` or `map<string, bytes>`.
    pub fn entry(&mut self, field: u32, key: &str, value: &[u8]) -> &mut Self {
        let mut e = Writer::new();
        e.string(1, key).bytes(2, value);
        self.message(field, &e)
    }

    /// A `google.protobuf.Timestamp`.
    pub fn time(&mut self, field: u32, at: std::time::SystemTime) -> &mut Self {
        let since = at.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let mut t = Writer::new();
        t.uint(1, since.as_secs())
            .uint(2, u64::from(since.subsec_nanos()));
        self.message(field, &t)
    }
}

/// The value of one field.
#[derive(Debug, Clone, Copy)]
pub enum Value<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

/// The fields of a message, in order. A malformed one ends the list.
pub fn fields(mut data: &[u8]) -> impl Iterator<Item = (u32, Value<'_>)> {
    fn number(data: &mut &[u8]) -> Option<u64> {
        let mut v = 0;
        for shift in (0..64).step_by(7) {
            let (b, rest) = data.split_first()?;
            *data = rest;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    fn take<'a>(data: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (a, b) = data.split_at_checked(n)?;
        *data = b;
        Some(a)
    }
    std::iter::from_fn(move || {
        if data.is_empty() {
            return None;
        }
        let key = number(&mut data)?;
        let value = match key & 7 {
            0 => Value::Int(number(&mut data)?),
            1 => Value::Bytes(take(&mut data, 8)?),
            2 => {
                let n = number(&mut data)?;
                Value::Bytes(take(&mut data, usize::try_from(n).ok()?)?)
            }
            5 => Value::Bytes(take(&mut data, 4)?),
            _ => return None,
        };
        Some(((key >> 3) as u32, value))
    })
}

/// Every occurrence of a length-delimited field.
pub fn all(data: &[u8], field: u32) -> impl Iterator<Item = &[u8]> {
    fields(data).filter_map(move |(f, v)| match v {
        Value::Bytes(b) if f == field => Some(b),
        _ => None,
    })
}

/// The last occurrence (the one that counts).
pub fn bytes(data: &[u8], field: u32) -> &[u8] {
    all(data, field).last().unwrap_or_default()
}

pub fn string(data: &[u8], field: u32) -> String {
    String::from_utf8_lossy(bytes(data, field)).into_owned()
}

pub fn uint(data: &[u8], field: u32) -> u64 {
    fields(data)
        .filter_map(|(f, v)| match v {
            Value::Int(n) if f == field => Some(n),
            _ => None,
        })
        .last()
        .unwrap_or(0)
}

/// A `map<string, string>`.
pub fn map(data: &[u8], field: u32) -> Vec<(String, String)> {
    all(data, field)
        .map(|e| (string(e, 1), string(e, 2)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_message_reads_back() {
        let mut m = Writer::new();
        m.uint(1, 300).string(2, "a").entry(3, "k", b"v").uint(4, 0);
        assert_eq!(uint(&m.0, 1), 300);
        assert_eq!(string(&m.0, 2), "a");
        assert_eq!(map(&m.0, 3), [("k".to_string(), "v".to_string())]);
        assert_eq!(fields(&m.0).count(), 3);
    }
}
