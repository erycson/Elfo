//! The `tagstruct` of PulseAudio's native protocol: values preceded by a byte that says their
//! type, integers big endian.

pub const INVALID: u32 = u32::MAX;

/// Reads the arguments of a command. Anything missing or of another type is `None`.
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn tag(&mut self, tag: u8) -> Option<()> {
        (self.take(1)?[0] == tag).then_some(())
    }

    fn word(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    #[cfg(test)]
    pub fn done(&self) -> bool {
        self.0.is_empty()
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.tag(b'B')?;
        Some(self.take(1)?[0])
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.tag(b'L')?;
        self.word()
    }

    pub fn bool(&mut self) -> Option<bool> {
        match self.take(1)?[0] {
            b'1' => Some(true),
            b'0' => Some(false),
            _ => None,
        }
    }

    /// `None` inside: the null string.
    pub fn string(&mut self) -> Option<Option<String>> {
        match self.take(1)?[0] {
            b'N' => Some(None),
            b't' => {
                let n = self.0.iter().position(|&b| b == 0)?;
                let text = String::from_utf8_lossy(self.take(n)?).into_owned();
                self.take(1)?;
                Some(Some(text))
            }
            _ => None,
        }
    }

    pub fn arbitrary(&mut self) -> Option<&'a [u8]> {
        self.tag(b'x')?;
        let n = self.word()?;
        self.take(n as usize)
    }

    pub fn timeval(&mut self) -> Option<(u32, u32)> {
        self.tag(b'T')?;
        Some((self.word()?, self.word()?))
    }

    /// (format, channels, rate).
    pub fn sample_spec(&mut self) -> Option<(u8, u8, u32)> {
        self.tag(b'a')?;
        let head = self.take(2)?;
        Some((head[0], head[1], self.word()?))
    }

    pub fn channel_map(&mut self) -> Option<Vec<u8>> {
        self.tag(b'm')?;
        let n = self.take(1)?[0];
        Some(self.take(n as usize)?.to_vec())
    }

    pub fn cvolume(&mut self) -> Option<Vec<u32>> {
        self.tag(b'v')?;
        let n = self.take(1)?[0];
        (0..n).map(|_| self.word()).collect()
    }

    /// The entries, without the NUL that ends a text value.
    pub fn proplist(&mut self) -> Option<Vec<(String, Vec<u8>)>> {
        self.tag(b'P')?;
        let mut list = Vec::new();
        while let Some(key) = self.string()? {
            self.u32()?;
            let mut value = self.arbitrary()?.to_vec();
            if value.last() == Some(&0) {
                value.pop();
            }
            list.push((key, value));
        }
        Some(list)
    }

    pub fn format_info(&mut self) -> Option<()> {
        self.tag(b'f')?;
        self.u8()?;
        self.proplist()?;
        Some(())
    }
}

/// Builds a reply or a message of the server.
#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    fn tagged(&mut self, tag: u8, bytes: &[u8]) -> &mut Writer {
        self.0.push(tag);
        self.0.extend_from_slice(bytes);
        self
    }

    pub fn u8(&mut self, v: u8) -> &mut Writer {
        self.tagged(b'B', &[v])
    }

    pub fn u32(&mut self, v: u32) -> &mut Writer {
        self.tagged(b'L', &v.to_be_bytes())
    }

    pub fn u64(&mut self, v: u64) -> &mut Writer {
        self.tagged(b'R', &v.to_be_bytes())
    }

    pub fn i64(&mut self, v: i64) -> &mut Writer {
        self.tagged(b'r', &v.to_be_bytes())
    }

    pub fn usec(&mut self, v: u64) -> &mut Writer {
        self.tagged(b'U', &v.to_be_bytes())
    }

    pub fn volume(&mut self, v: u32) -> &mut Writer {
        self.tagged(b'V', &v.to_be_bytes())
    }

    pub fn bool(&mut self, v: bool) -> &mut Writer {
        self.0.push(if v { b'1' } else { b'0' });
        self
    }

    pub fn timeval(&mut self, seconds: u32, microseconds: u32) -> &mut Writer {
        self.tagged(b'T', &seconds.to_be_bytes());
        self.0.extend_from_slice(&microseconds.to_be_bytes());
        self
    }

    pub fn string(&mut self, v: &str) -> &mut Writer {
        self.tagged(b't', v.as_bytes());
        self.0.push(0);
        self
    }

    pub fn null(&mut self) -> &mut Writer {
        self.0.push(b'N');
        self
    }

    pub fn sample_spec(&mut self, format: u8, channels: u8, rate: u32) -> &mut Writer {
        self.tagged(b'a', &[format, channels]);
        self.0.extend_from_slice(&rate.to_be_bytes());
        self
    }

    pub fn channel_map(&mut self, map: &[u8]) -> &mut Writer {
        self.tagged(b'm', &[map.len() as u8]);
        self.0.extend_from_slice(map);
        self
    }

    pub fn cvolume(&mut self, volumes: &[u32]) -> &mut Writer {
        self.tagged(b'v', &[volumes.len() as u8]);
        for v in volumes {
            self.0.extend_from_slice(&v.to_be_bytes());
        }
        self
    }

    pub fn proplist(&mut self, list: &[(String, Vec<u8>)]) -> &mut Writer {
        self.0.push(b'P');
        for (key, value) in list {
            let n = value.len() as u32 + 1;
            self.string(key).u32(n);
            self.tagged(b'x', &n.to_be_bytes());
            self.0.extend_from_slice(value);
            self.0.push(0);
        }
        self.null()
    }

    /// Plain PCM, the only encoding there is.
    pub fn pcm_format(&mut self) -> &mut Writer {
        self.0.push(b'f');
        self.u8(1).proplist(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_reads_back() {
        let list = [("application.name".to_string(), b"paplay".to_vec())];
        let mut w = Writer::default();
        w.u32(7).string("sink").null().bool(true);
        w.sample_spec(3, 2, 44100).channel_map(&[1, 2]);
        w.cvolume(&[0x10000, 0]).proplist(&list).pcm_format();
        let mut r = Reader(&w.0);
        assert_eq!(r.u32(), Some(7));
        assert_eq!(r.string(), Some(Some("sink".to_string())));
        assert_eq!(r.string(), Some(None));
        assert_eq!(r.bool(), Some(true));
        assert_eq!(r.sample_spec(), Some((3, 2, 44100)));
        assert_eq!(r.channel_map(), Some(vec![1, 2]));
        assert_eq!(r.cvolume(), Some(vec![0x10000, 0]));
        assert_eq!(r.proplist(), Some(list.to_vec()));
        assert_eq!(r.format_info(), Some(()));
        assert!(r.done());
        assert_eq!(r.u32(), None);
    }
}
