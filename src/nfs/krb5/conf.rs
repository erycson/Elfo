//! `krb5.conf`: the default realm, where the KDCs are, which realm a host is in and which
//! enctypes to ask for. Without a KDC listed, the realm's SRV records in DNS name it.

use super::crypto;
use std::collections::BTreeMap;
use windows_sys::Win32::NetworkManagement::Dns::{
    DNS_QUERY_STANDARD, DNS_RECORDW, DNS_TYPE_SRV, DnsFree, DnsFreeRecordList, DnsQuery_W,
};

#[derive(Default, Debug)]
pub struct Conf {
    pub default_realm: Option<String>,
    /// Realm to its `kdc` entries, in order.
    kdcs: BTreeMap<String, Vec<String>>,
    /// Host or `.domain`, in lower case, to realm.
    domains: BTreeMap<String, String>,
    enctypes: Vec<i32>,
    no_dns: bool,
    /// Of each realm, and of every one (the empty name).
    pkinit: BTreeMap<String, Pkinit>,
}

/// The `pkinit_*` settings.
#[derive(Default, Debug)]
pub struct Pkinit {
    pub identities: Vec<String>,
    pub anchors: Vec<String>,
    pub kdc_hostname: Vec<String>,
    pub dh_min_bits: u32,
}

impl Pkinit {
    fn set(&mut self, name: &str, value: &str) {
        match name {
            "pkinit_identities" | "pkinit_identity" => self.identities.push(value.to_string()),
            "pkinit_anchors" => self.anchors.push(value.to_string()),
            "pkinit_kdc_hostname" => self.kdc_hostname.push(value.to_string()),
            "pkinit_dh_min_bits" => self.dh_min_bits = value.parse().unwrap_or_default(),
            _ => {}
        }
    }
}

impl Conf {
    pub fn parse(text: &str) -> Conf {
        let mut conf = Conf::default();
        let mut section = "";
        // The realm whose `{ }` block is open, and how deep the braces are.
        let (mut realm, mut depth) = (String::new(), 0usize);
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with(['#', ';']) {
                continue;
            }
            if let Some(name) = line.strip_prefix('[') {
                section = name.split(']').next().unwrap_or("");
                depth = 0;
                continue;
            }
            if line.starts_with('}') {
                depth = depth.saturating_sub(1);
                continue;
            }
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            let (name, value) = (name.trim(), value.trim());
            if value.starts_with('{') {
                if depth == 0 {
                    realm = name.to_string();
                }
                depth += 1;
                continue;
            }
            if name.starts_with("pkinit_") {
                let of = match (section, depth) {
                    ("libdefaults", _) => "",
                    ("realms", 1) => &realm,
                    _ => continue,
                };
                conf.pkinit
                    .entry(of.to_string())
                    .or_default()
                    .set(name, value);
                continue;
            }
            match (section, name) {
                ("libdefaults", "default_realm") => conf.default_realm = Some(value.to_string()),
                ("libdefaults", "dns_lookup_kdc") => {
                    conf.no_dns = matches!(value, "false" | "no" | "0" | "off");
                }
                ("libdefaults", "permitted_enctypes" | "default_tkt_enctypes") => {
                    for one in value.split([' ', ',', '\t']) {
                        for &etype in crypto::named(one) {
                            if !conf.enctypes.contains(&etype) {
                                conf.enctypes.push(etype);
                            }
                        }
                    }
                }
                ("realms", "kdc") if depth == 1 => {
                    conf.kdcs
                        .entry(realm.clone())
                        .or_default()
                        .push(value.to_string());
                }
                ("domain_realm", _) => {
                    conf.domains
                        .insert(name.to_ascii_lowercase(), value.to_string());
                }
                _ => {}
            }
        }
        conf
    }

    /// The PKINIT settings of a realm, if they name an identity.
    pub fn pkinit(&self, realm: &str) -> Option<&Pkinit> {
        [realm, ""]
            .iter()
            .find_map(|r| self.pkinit.get(*r).filter(|p| !p.identities.is_empty()))
    }

    /// The enctypes to offer, preferred first.
    pub fn enctypes(&self) -> Vec<i32> {
        if self.enctypes.is_empty() {
            crypto::SUPPORTED.to_vec()
        } else {
            self.enctypes.clone()
        }
    }

    /// The realm of a server: that of its name or of the closest domain above it in
    /// `[domain_realm]`, else the default.
    pub fn realm_of(&self, host: &str) -> Option<String> {
        let host = host.to_ascii_lowercase();
        let mut name = host.as_str();
        loop {
            if let Some(realm) = self.domains.get(name) {
                return Some(realm.clone());
            }
            // `.domain` first, then the domain as a name of its own.
            name = match name.strip_prefix('.') {
                Some(domain) => domain,
                None => match name.find('.') {
                    Some(dot) => &name[dot..],
                    None => return self.default_realm.clone(),
                },
            };
        }
    }

    /// `host[:port]` of the KDCs of a realm.
    pub fn kdcs(&self, realm: &str) -> Vec<String> {
        match self.kdcs.get(realm) {
            Some(listed) => listed.clone(),
            None if !self.no_dns => from_dns(realm),
            None => Vec::new(),
        }
    }
}

/// The targets of `_kerberos._tcp.REALM`, by priority.
fn from_dns(realm: &str) -> Vec<String> {
    let name: Vec<u16> = format!("_kerberos._tcp.{realm}\0").encode_utf16().collect();
    let mut records = std::ptr::null_mut();
    // SAFETY: a terminated name; the records are freed below.
    let status = unsafe {
        DnsQuery_W(
            name.as_ptr(),
            DNS_TYPE_SRV,
            DNS_QUERY_STANDARD,
            std::ptr::null_mut(),
            &mut records,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Vec::new();
    }
    let mut found = Vec::new();
    // The wide call fills wide records.
    let mut at = records.cast::<DNS_RECORDW>().cast_const();
    // SAFETY: the list DNS returned, each record ending the list or naming the next; an SRV
    // record has SRV data with a terminated target.
    unsafe {
        while let Some(record) = at.as_ref() {
            if record.wType == DNS_TYPE_SRV {
                let srv = record.Data.SRV;
                let length = (0..).take_while(|&i| *srv.pNameTarget.add(i) != 0).count();
                let target = std::slice::from_raw_parts(srv.pNameTarget, length);
                found.push((
                    srv.wPriority,
                    format!("{}:{}", String::from_utf16_lossy(target), srv.wPort),
                ));
            }
            at = record.pNext.cast::<DNS_RECORDW>().cast_const();
        }
        DnsFree(records.cast_const().cast(), DnsFreeRecordList);
    }
    found.sort();
    found.into_iter().map(|(_, kdc)| kdc).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_read() {
        let conf = Conf::parse(
            "# comment\n[libdefaults]\n default_realm = A.TEST\n \
             permitted_enctypes = aes128-cts aes256-sha2 des3-cbc-sha1\n dns_lookup_kdc = false\n\
             [realms]\n A.TEST = {\n  pkinit_identities = FILE:c,k\n  pkinit_anchors = FILE:ca\n  kdc = one:88\n  auth_to_local_names = {\n   x = y\n  }\n  \
             kdc = two\n }\n B.TEST = {\n  kdc = three\n }\n\
             [domain_realm]\n .b.test = B.TEST\n one.test = B.TEST\n",
        );
        assert_eq!(conf.default_realm.as_deref(), Some("A.TEST"));
        assert_eq!(conf.enctypes(), [17, 20]);
        assert_eq!(conf.kdcs("A.TEST"), ["one:88", "two"]);
        assert_eq!(conf.kdcs("B.TEST"), ["three"]);
        assert!(conf.kdcs("C.TEST").is_empty());
        assert_eq!(conf.pkinit("A.TEST").expect("set").identities, ["FILE:c,k"]);
        assert!(conf.pkinit("B.TEST").is_none());
        for (host, realm) in [
            ("nfs.b.test", "B.TEST"),
            ("deep.nfs.b.test", "B.TEST"),
            ("one.test", "B.TEST"),
            ("other.test", "A.TEST"),
            ("short", "A.TEST"),
        ] {
            assert_eq!(conf.realm_of(host).as_deref(), Some(realm), "{host}");
        }
    }
}
