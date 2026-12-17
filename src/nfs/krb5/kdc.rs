//! The exchanges with a KDC (RFC 4120) over TCP: a ticket-granting ticket from a key of a
//! keytab, and tickets for services from it.

use super::conf::Conf;
use super::crypto::{self, Key};
use super::der::{self, Value, field, sequence};
use super::keytab::{Entry, Principal};
use super::pkinit::{self, Identity};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const AS_REQ: u8 = 10;
const AS_REP: u8 = 11;
const TGS_REQ: u8 = 12;
const TGS_REP: u8 = 13;
const AP_REQ: u8 = 14;
const KRB_ERROR: u8 = 30;

const PA_TGS_REQ: i64 = 1;
const PA_ENC_TIMESTAMP: i64 = 2;
const PA_FX_COOKIE: i64 = 133;

const PREAUTH_REQUIRED: i64 = 25;
const SKEW: i64 = 37;
const DH_NOT_ACCEPTED: i64 = 65;

/// `KDC-options`: canonicalize the names asked for.
const CANONICALIZE: u32 = 0x0001_0000;

/// A ticket and what is needed to use it.
#[derive(Clone)]
pub struct Ticket {
    pub client: Principal,
    pub server: Principal,
    /// The ticket, as the server is shown it.
    pub ticket: Vec<u8>,
    pub key: Key,
    /// Seconds since 1970, by the KDC's clock.
    pub end: i64,
}

/// Seconds the KDC's clock is ahead of this one, learnt when a request is refused for it.
static SKEWED: AtomicI64 = AtomicI64::new(0);

/// The KDC's time: seconds since 1970 and microseconds.
pub fn now() -> (i64, i64) {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (
        t.as_secs() as i64 + SKEWED.load(Ordering::Relaxed),
        i64::from(t.subsec_micros()),
    )
}

/// `KerberosTime`: `YYYYMMDDHHMMSSZ`.
pub fn time(seconds: i64) -> Vec<u8> {
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // The civil date of a day number, in eras of 400 years that start in March.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let text = format!(
        "{year:04}{month:02}{day:02}{:02}{:02}{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    );
    der::tlv(der::GENERALIZED_TIME, text.as_bytes())
}

pub fn seconds(text: &str) -> Option<i64> {
    let number = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(4, 6)?, number(6, 8)?);
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + number(8, 10)? * 3600 + number(10, 12)? * 60 + number(12, 14)?)
}

fn name(p: &Principal) -> Vec<u8> {
    let parts: Vec<Vec<u8>> = p.name.iter().map(|s| der::string(s)).collect();
    sequence(&[
        field(0, der::integer(i64::from(p.kind))),
        field(1, sequence(&parts)),
    ])
}

fn read_name(value: Value, realm: &str) -> Option<Principal> {
    Some(Principal {
        realm: realm.to_string(),
        kind: value.get(0)?.int()? as i32,
        name: value
            .get(1)?
            .items()
            .iter()
            .map(|s| s.text().map(str::to_string))
            .collect::<Option<_>>()?,
    })
}

pub fn encrypted(key: &Key, usage: u32, plain: &[u8]) -> Vec<u8> {
    sequence(&[
        field(0, der::integer(i64::from(key.etype))),
        field(2, der::octets(&key.encrypt(usage, plain))),
    ])
}

/// The plain text of an `EncryptedData`.
pub fn decrypted(value: Value, key: &Key, usage: u32) -> Option<Vec<u8>> {
    if value.get(0)?.int()? != i64::from(key.etype) {
        return None;
    }
    key.decrypt(usage, value.get(2)?.content)
}

/// `AP-REQ`: a ticket with an authenticator that shows its key is held. The authenticator
/// carries a checksum of a type and, for the tickets of a service, a key of its own.
pub fn ap_request(
    ticket: &Ticket,
    usage: u32,
    options: u32,
    checksum: (i64, &[u8]),
    subkey: Option<&Key>,
    sequence_number: Option<u32>,
) -> Vec<u8> {
    let (seconds, micros) = now();
    let mut parts = vec![
        field(0, der::integer(5)),
        field(1, der::string(&ticket.client.realm)),
        field(2, name(&ticket.client)),
        field(
            3,
            sequence(&[
                field(0, der::integer(checksum.0)),
                field(1, der::octets(checksum.1)),
            ]),
        ),
        field(4, der::integer(micros)),
        field(5, time(seconds)),
    ];
    if let Some(key) = subkey {
        parts.push(field(
            6,
            sequence(&[
                field(0, der::integer(i64::from(key.etype))),
                field(1, der::octets(&key.bytes)),
            ]),
        ));
    }
    if let Some(n) = sequence_number {
        parts.push(field(7, der::integer(i64::from(n))));
    }
    let authenticator = der::tlv(der::application(2), &sequence(&parts));
    der::tlv(
        der::application(AP_REQ),
        &sequence(&[
            field(0, der::integer(5)),
            field(1, der::integer(i64::from(AP_REQ))),
            field(2, der::flags(options)),
            field(3, ticket.ticket.clone()),
            field(4, encrypted(&ticket.key, usage, &authenticator)),
        ]),
    )
}

pub fn read_key(value: Value) -> Option<Key> {
    Key::new(value.get(0)?.int()? as i32, value.get(1)?.content)
}

/// Sends a request to a KDC of the realm and reads its answer.
fn send(conf: &Conf, realm: &str, request: &[u8]) -> Result<Vec<u8>, String> {
    let kdcs = conf.kdcs(realm);
    if kdcs.is_empty() {
        return Err(format!("no KDC known for the realm {realm}"));
    }
    let mut last = String::new();
    for kdc in &kdcs {
        let kdc = kdc.strip_prefix("tcp/").unwrap_or(kdc);
        // A name, `name:port` or `[IPv6]:port`.
        let with_port = if kdc.ends_with(']') || !kdc.contains(':') {
            format!("{kdc}:88")
        } else if !kdc.starts_with('[') && kdc.matches(':').count() > 1 {
            format!("[{kdc}]:88")
        } else {
            kdc.to_string()
        };
        match exchange(&with_port, request) {
            Ok(reply) => return Ok(reply),
            Err(e) => last = format!("KDC {with_port}: {e}"),
        }
    }
    Err(last)
}

fn exchange(kdc: &str, request: &[u8]) -> std::io::Result<Vec<u8>> {
    let wait = Duration::from_secs(10);
    let mut failed = std::io::Error::from(std::io::ErrorKind::NotFound);
    for address in kdc.to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, wait) {
            Ok(mut s) => {
                s.set_read_timeout(Some(wait))?;
                let mut message = (request.len() as u32).to_be_bytes().to_vec();
                message.extend_from_slice(request);
                s.write_all(&message)?;
                let mut length = [0; 4];
                s.read_exact(&mut length)?;
                let length = u32::from_be_bytes(length) as usize;
                if length > 1 << 20 {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                let mut reply = vec![0; length];
                s.read_exact(&mut reply)?;
                return Ok(reply);
            }
            Err(e) => failed = e,
        }
    }
    Err(failed)
}

/// What a KDC refused.
struct Refused {
    code: i64,
    server_time: Option<i64>,
    text: String,
    /// The pre-authentication it asks for, as `(type, value)`.
    data: Vec<(i64, Vec<u8>)>,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let what = match self.code {
            6 => "client not found in the KDC's database",
            7 => "server not found in the KDC's database",
            14 => "no enctype in common",
            18 => "credentials revoked",
            23 => "password expired",
            24 => "pre-authentication failed (is the keytab's key the KDC's?)",
            SKEW => "clock skew too great",
            61 => "the certificate does not name the principal",
            62 => "the KDC cannot verify the client's certificate",
            70 => "the certificate's revocation cannot be checked",
            75 => "the certificate does not match the client",
            _ => "request refused",
        };
        write!(f, "KDC error {}: {what} {}", self.code, self.text)
    }
}

fn pa_data(value: Value) -> Vec<(i64, Vec<u8>)> {
    value
        .items()
        .iter()
        .filter_map(|p| Some((p.get(1)?.int()?, p.get(2)?.content.to_vec())))
        .collect()
}

fn refused(reply: &[u8]) -> Option<Refused> {
    let error = Value::parse(reply, der::application(KRB_ERROR))?;
    let error = Value::parse(error.content, der::SEQUENCE)?;
    Some(Refused {
        code: error.get(6)?.int()?,
        server_time: error.get(4).and_then(|t| seconds(t.text()?)),
        text: error
            .get(11)
            .and_then(|t| t.text().map(str::to_string))
            .unwrap_or_default(),
        data: error
            .get(12)
            .and_then(|d| Value::parse(d.content, der::SEQUENCE).map(pa_data))
            .unwrap_or_default(),
    })
}

fn padata(kind: i64, value: &[u8]) -> Vec<u8> {
    sequence(&[field(1, der::integer(kind)), field(2, der::octets(value))])
}

fn body(client: Option<&Principal>, server: &Principal, nonce: u32, enctypes: &[i32]) -> Vec<u8> {
    let mut parts = vec![field(0, der::flags(CANONICALIZE))];
    if let Some(client) = client {
        parts.push(field(1, name(client)));
    }
    let types: Vec<Vec<u8>> = enctypes
        .iter()
        .map(|&e| der::integer(i64::from(e)))
        .collect();
    parts.extend([
        field(2, der::string(&server.realm)),
        field(3, name(server)),
        // A day; the KDC cuts it to what its policy allows.
        field(5, time(now().0 + 86_400)),
        field(7, der::integer(i64::from(nonce))),
        field(8, sequence(&types)),
    ]);
    sequence(&parts)
}

fn request(kind: u8, padata: &[Vec<u8>], body: Vec<u8>) -> Vec<u8> {
    der::tlv(
        der::application(kind),
        &sequence(&[
            field(1, der::integer(5)),
            field(2, der::integer(i64::from(kind))),
            field(3, sequence(padata)),
            field(4, body),
        ]),
    )
}

/// The ticket of an `AS-REP` or `TGS-REP`, whose encrypted part opens with `key`.
fn reply(data: &[u8], kind: u8, key: &Key, usage: u32, nonce: u32) -> Result<Ticket, String> {
    let read = || -> Option<Ticket> {
        let outer = Value::parse(data, der::application(kind))?;
        let outer = Value::parse(outer.content, der::SEQUENCE)?;
        let realm = outer.get(3)?.text()?;
        let client = read_name(outer.get(4)?, realm)?;
        let ticket = outer.get(5)?.raw.to_vec();
        let plain = decrypted(outer.get(6)?, key, usage)?;
        // `EncASRepPart` or `EncTGSRepPart`: some KDCs send the second for both.
        let (part, _) = der::read(&plain)?;
        let part = Value::parse(part.content, der::SEQUENCE)?;
        if part.get(2)?.int()? != i64::from(nonce) {
            return None;
        }
        Some(Ticket {
            client,
            server: read_name(part.get(10)?, part.get(9)?.text()?)?,
            ticket,
            key: read_key(part.get(0)?)?,
            end: seconds(part.get(7)?.text()?)?,
        })
    };
    read().ok_or_else(|| "the KDC's reply does not open with the key".to_string())
}

fn nonce() -> u32 {
    u32::from_be_bytes(crypto::random()) >> 1
}

/// A ticket-granting ticket for the principal of these keys.
pub fn login(
    conf: &Conf,
    keys: &[&Entry],
    mut identity: Option<Identity>,
) -> Result<Ticket, String> {
    let client = &keys.first().ok_or("no key for the principal")?.principal;
    let wanted: Vec<i32> = conf
        .enctypes()
        .into_iter()
        .filter(|&e| keys.iter().any(|k| k.key.etype == e))
        .collect();
    if wanted.is_empty() {
        return Err(format!("{client}: no key of a permitted enctype"));
    }
    let server = Principal {
        realm: client.realm.clone(),
        name: vec!["krbtgt".to_string(), client.realm.clone()],
        kind: 2,
    };
    // The newest key of an enctype.
    let newest = |etype: i32| {
        keys.iter()
            .filter(|k| k.key.etype == etype)
            .max_by_key(|k| k.kvno)
    };
    let mut preauth: Vec<Vec<u8>> = Vec::new();
    let mut key = &newest(wanted[0]).expect("filtered above").key;
    let mut corrected = false;
    // Whether the KDC asked for a certificate, and the token it wants signed with it.
    let mut certify = false;
    let mut freshness: Option<Vec<u8>> = None;
    for _ in 0..5 {
        let nonce = nonce();
        let body = body(Some(client), &server, nonce, &wanted);
        let mut sent = preauth.clone();
        let mut exchange = None;
        if let Some(identity) = &identity {
            if certify {
                let (value, kept) = identity.request(&body, nonce, freshness.as_deref())?;
                sent.push(padata(pkinit::PA_PK_AS_REQ, &value));
                exchange = Some(kept);
            } else if sent.is_empty() {
                sent.push(padata(pkinit::PA_AS_FRESHNESS, &[]));
            }
        }
        let message = request(AS_REQ, &sent, body);
        let data = send(conf, &client.realm, &message)?;
        let Some(no) = refused(&data) else {
            // The KDC says which key it used.
            let outer = Value::parse(&data, der::application(AS_REP))
                .and_then(|v| Value::parse(v.content, der::SEQUENCE));
            let etype = outer.and_then(|v| v.get(6)?.get(0)?.int());
            if let (Some(identity), Some(exchange)) = (&identity, &exchange) {
                let value = outer
                    .and_then(|v| v.get(2))
                    .map(pa_data)
                    .unwrap_or_default()
                    .into_iter()
                    .find(|(kind, _)| *kind == pkinit::PA_PK_AS_REP)
                    .ok_or("the KDC's reply has no PKINIT part")?
                    .1;
                let etype = etype.ok_or("a reply without an enctype")?;
                let key = identity.key(exchange, &value, etype as i32, &client.realm)?;
                return reply(&data, AS_REP, &key, 3, nonce);
            }
            if let Some(k) = etype.and_then(|e| newest(e as i32)) {
                key = &k.key;
            }
            return reply(&data, AS_REP, key, 3, nonce);
        };
        match no.code {
            PREAUTH_REQUIRED => {
                // `PA-ETYPE-INFO2` names the enctypes the KDC has keys of, preferred first.
                let offered = no
                    .data
                    .iter()
                    .find(|(kind, _)| *kind == 19)
                    .and_then(|(_, v)| Value::parse(v, der::SEQUENCE))
                    .and_then(|list| {
                        list.items()
                            .iter()
                            .filter_map(|one| one.get(0)?.int())
                            .find(|&e| wanted.contains(&(e as i32)))
                    });
                if let Some(k) = offered.and_then(|e| newest(e as i32)) {
                    key = &k.key;
                }
            }
            DH_NOT_ACCEPTED if identity.as_ref().is_some_and(|i| i.bits < 4096) => {
                identity.as_mut().expect("checked above").bits = 4096;
                continue;
            }
            SKEW if !corrected && no.server_time.is_some() => {
                let server = no.server_time.expect("checked above");
                SKEWED.fetch_add(server - now().0, Ordering::Relaxed);
                corrected = true;
            }
            _ => return Err(format!("{client}: {no}")),
        }
        let found = |want: i64| no.data.iter().find(|(kind, _)| *kind == want);
        if no.code == PREAUTH_REQUIRED {
            certify = identity.is_some() && found(pkinit::PA_PK_AS_REQ).is_some();
            freshness = found(pkinit::PA_AS_FRESHNESS).map(|(_, v)| v.clone());
        }
        preauth = if certify {
            Vec::new()
        } else {
            let (seconds, micros) = now();
            let stamp = sequence(&[field(0, time(seconds)), field(1, der::integer(micros))]);
            vec![padata(PA_ENC_TIMESTAMP, &encrypted(key, 1, &stamp))]
        };
        preauth.extend(
            no.data
                .iter()
                .filter(|(kind, _)| *kind == PA_FX_COOKIE)
                .map(|(kind, v)| padata(*kind, v)),
        );
    }
    Err(format!(
        "{client}: the KDC keeps asking for pre-authentication"
    ))
}

/// A ticket for `server` with the ticket-granting ticket `tgt`.
fn grant(conf: &Conf, tgt: &Ticket, server: &Principal) -> Result<Ticket, String> {
    let nonce = nonce();
    let body = body(None, server, nonce, &conf.enctypes());
    let subkey = Key::fresh(tgt.key.etype).expect("the enctype of a key");
    let proof = ap_request(
        tgt,
        7,
        0,
        (tgt.key.checksum_type(), &tgt.key.checksum(6, &body)),
        Some(&subkey),
        None,
    );
    let message = request(TGS_REQ, &[padata(PA_TGS_REQ, &proof)], body);
    // The KDC that knows the ticket-granting service named in the ticket.
    let realm = tgt.server.name.last().ok_or("a ticket without a service")?;
    let data = send(conf, realm, &message)?;
    match refused(&data) {
        Some(no) => Err(format!("{server}: {no}")),
        None => reply(&data, TGS_REP, &subkey, 9, nonce),
    }
}

/// A ticket for `server`, crossing to its realm when it is not that of `tgt`, and following the
/// referrals of the KDCs to the realm that has it (RFC 6806).
pub fn service(conf: &Conf, tgt: &Ticket, server: &Principal) -> Result<Ticket, String> {
    referred(tgt, server, |tgt, server| grant(conf, tgt, server))
}

fn referred(
    tgt: &Ticket,
    server: &Principal,
    mut grant: impl FnMut(&Ticket, &Principal) -> Result<Ticket, String>,
) -> Result<Ticket, String> {
    let mut tgt = tgt.clone();
    let mut realm = server.realm.clone();
    // As many steps as MIT takes.
    for _ in 0..10 {
        // The realm whose KDC the ticket-granting ticket is for.
        let at = tgt.server.name.last().cloned().unwrap_or_default();
        let across = at != realm;
        let asked = if across {
            Principal {
                realm: at,
                name: vec!["krbtgt".to_string(), realm.clone()],
                kind: 2,
            }
        } else {
            Principal {
                realm: at,
                ..server.clone()
            }
        };
        let got = grant(&tgt, &asked)?;
        match got.server.name.as_slice() {
            // A ticket for another KDC: the one asked for on the way, or a referral.
            [service, next] if service == "krbtgt" => {
                if !across {
                    realm = next.clone();
                }
                tgt = got;
            }
            _ => return Ok(got),
        }
    }
    Err(format!("{server}: too many referrals between realms"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referrals_lead_to_the_realm_of_the_server() {
        let principal = |realm: &str, name: &str| Principal {
            realm: realm.to_string(),
            name: name.split('/').map(str::to_string).collect(),
            kind: 2,
        };
        let ticket = |server: Principal| Ticket {
            client: principal("A", "alice"),
            server,
            ticket: Vec::new(),
            key: Key::fresh(super::super::crypto::AES128_SHA1).expect("a key"),
            end: 0,
        };
        let ask = |realm: &str| {
            let mut asked = Vec::new();
            let got = referred(
                &ticket(principal("A", "krbtgt/A")),
                &principal(realm, "nfs/files"),
                |_, server| {
                    asked.push(server.to_string());
                    Ok(ticket(match server.to_string().as_str() {
                        "nfs/files@A" => principal("A", "krbtgt/B"),
                        // The way to `B` goes through `C`.
                        "krbtgt/B@A" => principal("A", "krbtgt/C"),
                        "krbtgt/B@C" => principal("C", "krbtgt/B"),
                        "nfs/files@B" => server.clone(),
                        other => panic!("{other}"),
                    }))
                },
            )
            .expect("a ticket");
            assert_eq!(got.server.to_string(), "nfs/files@B");
            asked
        };
        // `A` is asked about a server it refers to `B`.
        assert_eq!(ask("A"), ["nfs/files@A", "nfs/files@B"]);
        assert_eq!(ask("B"), ["krbtgt/B@A", "krbtgt/B@C", "nfs/files@B"]);
    }

    #[test]
    fn times_go_and_come_back() {
        for (at, text) in [
            (0, "19700101000000Z"),
            (951_782_400, "20000229000000Z"),
            (1_797_431_045, "20261216142405Z"),
            (2_147_483_647, "20380119031407Z"),
        ] {
            assert_eq!(&time(at)[2..], text.as_bytes());
            assert_eq!(seconds(text), Some(at), "{text}");
        }
    }
}
