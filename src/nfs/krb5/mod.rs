//! Kerberos for NFS volumes (`sec=krb5`, `krb5i`, `krb5p`). A machine outside a domain has no
//! Windows credentials for a Linux realm, so this is a client of its own, with the files a
//! Linux host would have, kept in `ELFO_HOME`: `krb5.conf`, the machine's `krb5.keytab`, which
//! `root` uses, and a credential cache `krb5cc_<uid>` for each other user.

mod conf;
mod crypto;
mod der;
mod gss;
mod kdc;
mod keytab;
mod modp;
mod pkinit;
pub mod rpcsec;

pub use kdc::Ticket;

use conf::Conf;
use keytab::{Entry, Principal};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// The tickets for the NFS service of one server.
pub struct Client {
    home: PathBuf,
    /// The server's name, which its principal is made of.
    server: String,
    tickets: Mutex<BTreeMap<u32, Ticket>>,
}

/// Which principal of a keytab stands for the machine, as `rpc.gssd` picks it.
fn machine<'a>(
    entries: &'a [Entry],
    short: &str,
    full: &str,
    realm: &str,
) -> Option<&'a Principal> {
    let account = format!("{}$", short.to_ascii_uppercase());
    let services = ["root", "nfs", "host"];
    let is = |p: &Principal, service: &str, host: Option<&str>| {
        p.name.len() == 2
            && p.name[0] == service
            && host.is_none_or(|h| p.name[1].eq_ignore_ascii_case(h))
    };
    let pick = |want: &dyn Fn(&Principal) -> bool| {
        // The server's realm first; a key of another one may be trusted by it.
        let of = |e: &&Entry| want(&e.principal);
        entries
            .iter()
            .filter(of)
            .find(|e| e.principal.realm == realm)
            .or_else(|| entries.iter().find(of))
            .map(|e| &e.principal)
    };
    pick(&|p| p.name == [account.clone()])
        .or_else(|| {
            services
                .iter()
                .find_map(|s| pick(&|p| is(p, s, Some(full))))
        })
        .or_else(|| services.iter().find_map(|s| pick(&|p| is(p, s, None))))
}

/// This computer's name, with its domain when it has one.
fn computer() -> String {
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNamePhysicalDnsFullyQualified, GetComputerNameExW,
    };
    let mut name = [0u16; 256];
    let mut length = name.len() as u32;
    // SAFETY: a buffer of the length given.
    let ok = unsafe {
        GetComputerNameExW(
            ComputerNamePhysicalDnsFullyQualified,
            name.as_mut_ptr(),
            &mut length,
        )
    };
    if ok == 0 {
        return "localhost".to_string();
    }
    String::from_utf16_lossy(&name[..length as usize]).to_ascii_lowercase()
}

impl Client {
    pub fn new(server: &str) -> Client {
        Client {
            home: crate::store::home(),
            server: server.trim_end_matches('.').to_ascii_lowercase(),
            tickets: Mutex::new(BTreeMap::new()),
        }
    }

    fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        let path = self.home.join(name);
        std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The ticket `uid` shows the server, asking the KDC for one when the last has ended.
    pub fn ticket(&self, uid: u32) -> Result<Ticket, String> {
        let mut tickets = self.tickets.lock().expect("nfs tickets");
        let lasts = |end: i64| end > kdc::now().0 + 60;
        if let Some(t) = tickets.get(&uid).filter(|t| lasts(t.end)) {
            return Ok(t.clone());
        }
        let conf = Conf::parse(&String::from_utf8_lossy(&self.read("krb5.conf")?));
        let realm = conf
            .realm_of(&self.server)
            .ok_or("krb5.conf: no default_realm and no [domain_realm] entry for the server")?;
        let service = Principal {
            realm: realm.clone(),
            name: vec!["nfs".to_string(), self.server.clone()],
            kind: 3,
        };
        let ticket = if uid == 0 {
            let entries = keytab::keytab(&self.read("krb5.keytab")?)
                .map_err(|e| format!("krb5.keytab: {e}"))?;
            let full = computer();
            let short = full.split('.').next().unwrap_or(&full);
            let who = machine(&entries, short, &full, &realm)
                .ok_or("krb5.keytab: no machine principal of an enctype spoken")?;
            let keys: Vec<&Entry> = entries.iter().filter(|e| e.principal == *who).collect();
            // A certificate that does not load leaves the keytab's key, as in the Linux
            // library; what it says is added to the KDC's refusal.
            let identity = conf
                .pkinit(&who.realm)
                .map(|settings| pkinit::Identity::load(&self.home, settings));
            let tgt = match identity {
                Some(Err(why)) => {
                    kdc::login(&conf, &keys, None).map_err(|e| format!("{e}; PKINIT: {why}"))?
                }
                Some(Ok(identity)) => kdc::login(&conf, &keys, Some(identity))?,
                None => kdc::login(&conf, &keys, None)?,
            };
            kdc::service(&conf, &tgt, &service)?
        } else {
            let name = format!("krb5cc_{uid}");
            let cached = keytab::ccache(&self.read(&name)?).map_err(|e| format!("{name}: {e}"))?;
            let ticket = |c: keytab::Cached| Ticket {
                client: c.client,
                server: c.server,
                ticket: c.ticket,
                key: c.key,
                end: c.end,
            };
            let (ready, grants): (Vec<_>, Vec<_>) = cached
                .into_iter()
                .filter(|c| lasts(c.end))
                .partition(|c| c.server.name == service.name && c.server.realm == realm);
            match ready.into_iter().next() {
                Some(c) => ticket(c),
                None => {
                    let tgt = grants
                        .into_iter()
                        .find(|c| c.server.name == ["krbtgt", c.client.realm.as_str()])
                        .ok_or_else(|| format!("{name}: no ticket still valid"))?;
                    kdc::service(&conf, &ticket(tgt), &service)?
                }
            }
        };
        tickets.insert(uid, ticket.clone());
        Ok(ticket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_machine_principal() {
        let entry = |realm: &str, name: &str| Entry {
            principal: Principal {
                realm: realm.to_string(),
                name: name.split('/').map(str::to_string).collect(),
                kind: 1,
            },
            kvno: 1,
            key: crypto::Key::fresh(crypto::AES128_SHA1).expect("a key"),
        };
        let entries = [
            entry("A", "alice"),
            entry("A", "host/other.a"),
            entry("B", "nfs/pc.a"),
            entry("A", "host/pc.a"),
            entry("A", "PC$"),
        ];
        let pick = |from: &[Entry]| {
            machine(from, "pc", "pc.a", "A")
                .map(ToString::to_string)
                .unwrap_or_default()
        };
        assert_eq!(pick(&entries), "PC$@A");
        assert_eq!(pick(&entries[..4]), "nfs/pc.a@B");
        assert_eq!(pick(&entries[..2]), "host/other.a@A");
        assert_eq!(pick(&entries[..1]), "");
    }
}
