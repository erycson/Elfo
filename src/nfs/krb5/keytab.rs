//! The files MIT Kerberos keeps credentials in: keytabs (version 2) and credential caches
//! (version 4).

use super::crypto::Key;

/// A name and its realm.
#[derive(Clone, PartialEq, Default, Debug)]
pub struct Principal {
    pub realm: String,
    pub name: Vec<String>,
    /// The name type.
    pub kind: i32,
}

impl std::fmt::Display for Principal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}@{}", self.name.join("/"), self.realm)
    }
}

/// One key of a keytab.
#[derive(Debug)]
pub struct Entry {
    pub principal: Principal,
    pub kvno: u32,
    pub key: Key,
}

/// One ticket of a credential cache.
pub struct Cached {
    pub client: Principal,
    pub server: Principal,
    pub key: Key,
    pub end: i64,
    pub ticket: Vec<u8>,
}

/// Big-endian fields taken off the front.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Data after a length of 16 bits, as keytabs have it.
    fn short(&mut self) -> Option<&'a [u8]> {
        let n = self.u16()?;
        self.take(usize::from(n))
    }

    /// Data after a length of 32 bits, as caches have it.
    fn long(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()?;
        self.take(n as usize)
    }

    fn text(data: &[u8]) -> String {
        String::from_utf8_lossy(data).into_owned()
    }

    fn cached_principal(&mut self) -> Option<Principal> {
        let kind = self.u32()? as i32;
        let parts = self.u32()?;
        let realm = Self::text(self.long()?);
        let mut name = Vec::new();
        for _ in 0..parts {
            name.push(Self::text(self.long()?));
        }
        Some(Principal { realm, name, kind })
    }
}

fn entry(data: &[u8]) -> Option<Entry> {
    let mut f = Fields(data);
    let parts = f.u16()?;
    let realm = Fields::text(f.short()?);
    let mut name = Vec::new();
    for _ in 0..parts {
        name.push(Fields::text(f.short()?));
    }
    let kind = f.u32()? as i32;
    let _timestamp = f.u32()?;
    let mut kvno = u32::from(f.u8()?);
    let etype = i32::from(f.u16()?);
    let key = f.short()?;
    // The whole number, when it did not fit in the byte.
    if let Some(wide) = f.u32().filter(|&v| v != 0) {
        kvno = wide;
    }
    Some(Entry {
        principal: Principal { realm, name, kind },
        kvno,
        key: Key::new(etype, key)?,
    })
}

/// The keys of the enctypes spoken.
pub fn keytab(data: &[u8]) -> Result<Vec<Entry>, &'static str> {
    let mut f = Fields(data);
    if f.take(2) != Some(&[5, 2]) {
        return Err("not a keytab of version 2");
    }
    let mut entries = Vec::new();
    while let Some(size) = f.u32() {
        let size = size as i32;
        let bytes = f.take(size.unsigned_abs() as usize).ok_or("cut short")?;
        // A negative size is a deleted entry.
        if size > 0 {
            entries.extend(entry(bytes));
        }
    }
    Ok(entries)
}

fn credential(f: &mut Fields) -> Option<Option<Cached>> {
    let client = f.cached_principal()?;
    let server = f.cached_principal()?;
    let etype = i32::from(f.u16()?);
    let key = f.long()?;
    let (_authtime, _starttime, end, _renew) = (f.u32()?, f.u32()?, f.u32()?, f.u32()?);
    let (_user_to_user, _flags) = (f.u8()?, f.u32()?);
    // Addresses and authorization data.
    for _ in 0..2 {
        for _ in 0..f.u32()? {
            f.u16()?;
            f.long()?;
        }
    }
    let ticket = f.long()?.to_vec();
    f.long()?;
    Some(Key::new(etype, key).map(|key| Cached {
        client,
        server,
        key,
        end: i64::from(end),
        ticket,
    }))
}

/// The tickets of the enctypes spoken.
pub fn ccache(data: &[u8]) -> Result<Vec<Cached>, &'static str> {
    let mut f = Fields(data);
    if f.take(2) != Some(&[5, 4]) {
        return Err("not a credential cache of version 4");
    }
    f.short().ok_or("cut short")?;
    f.cached_principal().ok_or("cut short")?;
    let mut all = Vec::new();
    while !f.0.is_empty() {
        let one = credential(&mut f).ok_or("cut short")?;
        // Settings are kept as credentials of a realm of their own.
        all.extend(one.filter(|c| c.server.realm != "X-CACHECONF:"));
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(out: &mut Vec<u8>, data: &[u8]) {
        out.extend_from_slice(&(data.len() as u16).to_be_bytes());
        out.extend_from_slice(data);
    }

    #[test]
    fn a_keytab_with_a_hole() {
        let mut one = 2u16.to_be_bytes().to_vec();
        for part in [&b"A.TEST"[..], b"nfs", b"host"] {
            short(&mut one, part);
        }
        one.extend_from_slice(&3u32.to_be_bytes());
        one.extend_from_slice(&0u32.to_be_bytes());
        one.push(1);
        one.extend_from_slice(&18u16.to_be_bytes());
        short(&mut one, &[9; 32]);
        one.extend_from_slice(&300u32.to_be_bytes());
        let mut data = vec![5, 2];
        data.extend_from_slice(&(-4i32).to_be_bytes());
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&(one.len() as u32).to_be_bytes());
        data.extend_from_slice(&one);
        let entries = keytab(&data).expect("a keytab");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].principal.to_string(), "nfs/host@A.TEST");
        assert_eq!((entries[0].kvno, entries[0].key.etype), (300, 18));
        assert!(keytab(&data[..20]).is_err());
        assert!(keytab(b"\x05\x01").is_err());
    }
}
