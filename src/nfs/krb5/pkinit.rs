//! PKINIT (RFC 4556): the client proves who it is with a certificate, and the key of the reply
//! comes from a Diffie-Hellman exchange. What `pkinit_identities` and `pkinit_anchors` of
//! `krb5.conf` configure in the Linux library that `rpc.gssd` uses.

use super::conf::Pkinit as Settings;
use super::crypto::{self, Key};
use super::der::{self, Value, field, sequence};
use super::{kdc, modp};
use num_bigint::BigUint;
use ring::digest;
use ring::signature::{self, EcdsaKeyPair, RsaKeyPair, UnparsedPublicKey};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use std::path::{Path, PathBuf};

/// The pre-authentication types of a request and of its reply.
pub const PA_PK_AS_REQ: i64 = 16;
pub const PA_PK_AS_REP: i64 = 17;
/// The token a KDC asks to be signed, to know the signature is new (RFC 8070).
pub const PA_AS_FRESHNESS: i64 = 150;

const OID: u8 = 0x06;
const SET: u8 = 0x31;
/// `[0]`, primitive: an implicitly tagged string.
const IMPLICIT_0: u8 = 0x80;

const SIGNED_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 1, 7, 2];
const CONTENT_TYPE: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 1, 9, 3];
const MESSAGE_DIGEST: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 1, 9, 4];
const AUTH_DATA: &[u8] = &[0x2B, 6, 1, 5, 2, 3, 1];
const DH_KEY_DATA: &[u8] = &[0x2B, 6, 1, 5, 2, 3, 2];
const DH_PUBLIC_NUMBER: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3E, 2, 1];
/// The extended key usage of a KDC's certificate.
const KP_KDC: &[u8] = &[0x2B, 6, 1, 5, 2, 3, 5];
/// The name of a principal in a certificate.
const PKINIT_SAN: &[u8] = &[0x2B, 6, 1, 5, 2, 2];
const SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1D, 0x11];
const SHA1: &[u8] = &[0x2B, 0x0E, 3, 2, 0x1A];
const SHA256: &[u8] = &[0x60, 0x86, 0x48, 1, 0x65, 3, 4, 2, 1];
const SHA384: &[u8] = &[0x60, 0x86, 0x48, 1, 0x65, 3, 4, 2, 2];
const SHA512: &[u8] = &[0x60, 0x86, 0x48, 1, 0x65, 3, 4, 2, 3];
const RSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 1, 1, 11];
const ECDSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 4, 3, 2];
const ECDSA_SHA384: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 4, 3, 3];

enum Signer {
    Rsa(RsaKeyPair),
    /// The key and the algorithms of its curve: identifier and digest of the signature.
    Ecdsa(EcdsaKeyPair, &'static [u8], &'static [u8]),
}

/// The client's certificate and key, and what it trusts.
pub struct Identity {
    certificates: Vec<CertificateDer<'static>>,
    signer: Signer,
    anchors: Vec<CertificateDer<'static>>,
    kdc_hostname: Vec<String>,
    /// The size of the group: 2048 or 4096 bits.
    pub bits: u32,
}

/// What a request leaves to be kept until its reply.
pub struct Exchange {
    secret: BigUint,
    prime: BigUint,
    nonce: u32,
}

/// `FILE:a,b`, `DIR:folder` or a path; relative ones are in `home`.
fn files(home: &Path, value: &str) -> Result<Vec<PathBuf>, String> {
    if let Some(folder) = value.strip_prefix("DIR:") {
        let folder = home.join(folder);
        let mut found: Vec<PathBuf> = std::fs::read_dir(&folder)
            .map_err(|e| format!("{}: {e}", folder.display()))?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| {
                p.extension()
                    .is_some_and(|x| ["crt", "key", "pem"].iter().any(|&y| x == y))
            })
            .collect();
        found.sort();
        return Ok(found);
    }
    let value = value.strip_prefix("FILE:").unwrap_or(value);
    if value.starts_with("PKCS11:") || value.starts_with("ENV:") {
        return Err(format!("{value}: only FILE:, DIR: and PKCS12: are read"));
    }
    Ok(value.split(',').map(|p| home.join(p.trim())).collect())
}

fn certificates(data: &[u8]) -> Vec<CertificateDer<'static>> {
    CertificateDer::pem_slice_iter(data)
        .filter_map(Result::ok)
        .collect()
}

/// The certificates (the leaf first) and the key of a PKCS#12 file with an empty password.
fn pkcs12(
    data: &[u8],
) -> Result<(Vec<CertificateDer<'static>>, Option<PrivateKeyDer<'static>>), String> {
    let store =
        p12_keystore::KeyStore::from_pkcs12(data, "", p12_keystore::Pkcs12ImportPolicy::Relaxed)
            .map_err(|e| format!("not readable without a password: {e}"))?;
    let (_, chain) = store.private_key_chain().ok_or("it holds no private key")?;
    let certificates = chain
        .certs()
        .iter()
        .map(|c| CertificateDer::from(c.as_der().to_vec()))
        .collect();
    let key = PrivateKeyDer::Pkcs8(chain.key().as_der().to_vec().into());
    Ok((certificates, Some(key)))
}

/// Puts the certificate of the key first, wherever the files listed it: a folder holds the
/// authorities too, and the first is taken for the client's.
fn leaf_first(chain: &mut [CertificateDer<'static>], signer: &Signer) {
    use ring::signature::KeyPair;
    let public: &[u8] = match signer {
        Signer::Rsa(k) => k.public().as_ref(),
        Signer::Ecdsa(k, ..) => k.public_key().as_ref(),
    };
    if public.is_empty() {
        return;
    }
    let owns = |c: &CertificateDer| c.as_ref().windows(public.len()).any(|w| w == public);
    if let Some(at) = chain.iter().position(owns) {
        chain[..=at].rotate_right(1);
    }
}

fn signer(key: &PrivateKeyDer) -> Result<Signer, String> {
    let der = key.secret_der();
    let rsa = match key {
        PrivateKeyDer::Pkcs1(_) => RsaKeyPair::from_der(der),
        _ => RsaKeyPair::from_pkcs8(der),
    };
    if let Ok(rsa) = rsa {
        return Ok(Signer::Rsa(rsa));
    }
    let random = ring::rand::SystemRandom::new();
    for (algorithm, identifier, hash) in [
        (
            &signature::ECDSA_P256_SHA256_ASN1_SIGNING,
            ECDSA_SHA256,
            SHA256,
        ),
        (
            &signature::ECDSA_P384_SHA384_ASN1_SIGNING,
            ECDSA_SHA384,
            SHA384,
        ),
    ] {
        if let Ok(pair) = EcdsaKeyPair::from_pkcs8(algorithm, der, &random) {
            return Ok(Signer::Ecdsa(pair, identifier, hash));
        }
    }
    Err("the private key is neither RSA of 2048 bits or more nor ECDSA P-256 or P-384".into())
}

impl Identity {
    /// Reads the first identity of `settings` that has both a certificate and its key.
    pub fn load(home: &Path, settings: &Settings) -> Result<Identity, String> {
        let mut anchors = Vec::new();
        for value in &settings.anchors {
            for path in files(home, value)? {
                let data = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                anchors.extend(certificates(&data));
            }
        }
        if anchors.is_empty() {
            return Err("pkinit_anchors names no certificate".to_string());
        }
        let mut last = "pkinit_identities names no certificate and key".to_string();
        for value in &settings.identities {
            let mut chain = Vec::new();
            let mut key = None;
            if let Some(name) = value.strip_prefix("PKCS12:") {
                // MIT's library asks for the password; with no one to ask, it is empty.
                let path = home.join(name.split(',').next().unwrap_or(name).trim());
                let data = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                (chain, key) = pkcs12(&data).map_err(|e| format!("{}: {e}", path.display()))?;
            }
            let paths = if value.starts_with("PKCS12:") {
                Vec::new()
            } else {
                files(home, value)?
            };
            for path in paths {
                match std::fs::read(&path) {
                    Ok(data) => {
                        chain.extend(certificates(&data));
                        key = key.or_else(|| PrivateKeyDer::from_pem_slice(&data).ok());
                    }
                    Err(e) => last = format!("{}: {e}", path.display()),
                }
            }
            match key {
                Some(key) if !chain.is_empty() => {
                    let signer = signer(&key)?;
                    leaf_first(&mut chain, &signer);
                    return Ok(Identity {
                        certificates: chain,
                        signer,
                        anchors,
                        kdc_hostname: settings.kdc_hostname.clone(),
                        bits: if settings.dh_min_bits > 2048 {
                            4096
                        } else {
                            2048
                        },
                    });
                }
                _ => {}
            }
        }
        Err(last)
    }

    /// The `PA-PK-AS-REQ` for a request whose body is `body` with that nonce, and what reads
    /// its reply. The authenticator repeats the nonce, as MIT's client does: its KDC puts the
    /// body's one in the reply.
    pub fn request(
        &self,
        body: &[u8],
        nonce: u32,
        freshness: Option<&[u8]>,
    ) -> Result<(Vec<u8>, Exchange), String> {
        let hex = if self.bits > 2048 {
            modp::P4096
        } else {
            modp::P2048
        };
        let prime = BigUint::parse_bytes(hex.as_bytes(), 16).expect("hexadecimal");
        let secret = BigUint::from_bytes_be(&crypto::random::<64>());
        let public = BigUint::from(2u32).modpow(&secret, &prime);
        let order = (&prime - 1u32) >> 1;
        let (seconds, micros) = kdc::now();
        let checksum = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, body);
        let mut authenticator = vec![
            field(0, der::integer(micros)),
            field(1, kdc::time(seconds)),
            field(2, der::integer(i64::from(nonce))),
            field(3, der::octets(checksum.as_ref())),
        ];
        if let Some(token) = freshness {
            authenticator.push(field(4, der::octets(token)));
        }
        let group = sequence(&[
            unsigned(&prime),
            unsigned(&BigUint::from(2u32)),
            unsigned(&order),
        ]);
        let value = sequence(&[
            sequence(&[der::tlv(OID, DH_PUBLIC_NUMBER), group]),
            bits(&unsigned(&public)),
        ]);
        let pack = sequence(&[field(0, sequence(&authenticator)), field(1, value)]);
        let signed = self.sign(AUTH_DATA, &pack)?;
        let request = sequence(&[der::tlv(IMPLICIT_0, &signed)]);
        let exchange = Exchange {
            secret,
            prime,
            nonce,
        };
        Ok((request, exchange))
    }

    /// A CMS `SignedData` of `content`, signed with the client's key.
    fn sign(&self, kind: &[u8], content: &[u8]) -> Result<Vec<u8>, String> {
        let (identifier, hash) = match &self.signer {
            Signer::Rsa(_) => (RSA_SHA256, SHA256),
            Signer::Ecdsa(_, identifier, hash) => (*identifier, *hash),
        };
        let summed = digest::digest(digest_of(hash).expect("one of ours"), content);
        // A `SET OF` is in the order of its encodings: the shorter attribute first.
        let mut attributes = [
            sequence(&[
                der::tlv(OID, CONTENT_TYPE),
                der::tlv(SET, &der::tlv(OID, kind)),
            ]),
            sequence(&[
                der::tlv(OID, MESSAGE_DIGEST),
                der::tlv(SET, &der::octets(summed.as_ref())),
            ]),
        ];
        attributes.sort();
        let attributes = attributes.concat();
        let message = der::tlv(SET, &attributes);
        let random = ring::rand::SystemRandom::new();
        let signed = match &self.signer {
            Signer::Rsa(key) => {
                let mut out = vec![0; key.public().modulus_len()];
                key.sign(&signature::RSA_PKCS1_SHA256, &random, &message, &mut out)
                    .map_err(|_| "signing failed")?;
                out
            }
            Signer::Ecdsa(key, ..) => key
                .sign(&random, &message)
                .map_err(|_| "signing failed")?
                .as_ref()
                .to_vec(),
        };
        let leaf = Certificate::read(&self.certificates[0]).ok_or("an unreadable certificate")?;
        let algorithm = sequence(&[der::tlv(OID, hash)]);
        let signer = sequence(&[
            der::integer(1),
            sequence(&[leaf.issuer.to_vec(), leaf.serial.to_vec()]),
            algorithm.clone(),
            der::tlv(der::context(0), &attributes),
            sequence(&[der::tlv(OID, identifier)]),
            der::octets(&signed),
        ]);
        let chain: Vec<u8> = self
            .certificates
            .iter()
            .flat_map(|c| c.as_ref().to_vec())
            .collect();
        let data = sequence(&[
            der::integer(3),
            der::tlv(SET, &algorithm),
            sequence(&[der::tlv(OID, kind), field(0, der::octets(content))]),
            der::tlv(der::context(0), &chain),
            der::tlv(SET, &signer),
        ]);
        Ok(sequence(&[der::tlv(OID, SIGNED_DATA), field(0, data)]))
    }

    /// The content of the KDC's `SignedData`, once its certificate is one of `realm`'s KDC and
    /// its signature is good.
    fn verified(&self, signed: &[u8], realm: &str) -> Result<Vec<u8>, String> {
        let bad = "the KDC's signed reply does not read";
        let outer = Value::parse(signed, der::SEQUENCE).ok_or(bad)?;
        let data = outer.get(0).ok_or(bad)?;
        let parts = data.items();
        let encapsulated = parts.get(2).ok_or(bad)?.items();
        if encapsulated.first().map(|v| v.content) != Some(DH_KEY_DATA) {
            return Err(bad.to_string());
        }
        let content = encapsulated
            .get(1)
            .and_then(|v| Value::parse(v.content, der::OCTET_STRING))
            .ok_or(bad)?
            .content;
        let sent: Vec<CertificateDer> = parts
            .iter()
            .find(|v| v.tag == der::context(0))
            .map(|v| {
                v.items()
                    .iter()
                    .map(|c| CertificateDer::from(c.raw.to_vec()))
                    .collect()
            })
            .unwrap_or_default();
        let signer = parts
            .last()
            .filter(|v| v.tag == SET)
            .and_then(|v| v.items().first().copied())
            .ok_or(bad)?;
        let fields = signer.items();
        // `sid` is an issuer and serial, or `[0]` a key identifier.
        let sid = fields.get(1).ok_or(bad)?;
        let leaf = sent
            .iter()
            .find(|c| {
                sid.tag == der::SEQUENCE
                    && Certificate::read(c)
                        .is_some_and(|c| [c.issuer, c.serial].concat() == sid.content)
            })
            .or_else(|| sent.first())
            .ok_or("the KDC sent no certificate")?;
        let hash = fields
            .get(2)
            .and_then(|v| v.items().first().copied())
            .ok_or(bad)?
            .content;
        let summing = digest_of(hash).ok_or("the KDC signs with a digest not spoken")?;
        let summed = digest::digest(summing, content);
        let attributes = fields
            .get(3)
            .filter(|v| v.tag == der::context(0))
            .ok_or(bad)?;
        let digest_matches = attributes.items().iter().any(|a| {
            let a = a.items();
            a.first().map(|v| v.content) == Some(MESSAGE_DIGEST)
                && a.get(1)
                    .and_then(|v| v.items().first().copied())
                    .is_some_and(|v| v.content == summed.as_ref())
        });
        if !digest_matches {
            return Err("the KDC's signature is not of its reply".to_string());
        }
        let signature = fields.get(5).ok_or(bad)?.content;
        let message = der::tlv(SET, attributes.content);
        self.trusted(leaf, &sent, realm)?;
        let key = Certificate::read(leaf).ok_or(bad)?;
        let algorithms: &[&dyn signature::VerificationAlgorithm] = match hash {
            SHA1 => &[&signature::RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY],
            SHA384 => &[
                &signature::RSA_PKCS1_2048_8192_SHA384,
                &signature::ECDSA_P384_SHA384_ASN1,
                &signature::ECDSA_P256_SHA384_ASN1,
            ],
            SHA512 => &[&signature::RSA_PKCS1_2048_8192_SHA512],
            _ => &[
                &signature::RSA_PKCS1_2048_8192_SHA256,
                &signature::ECDSA_P256_SHA256_ASN1,
                &signature::ECDSA_P384_SHA256_ASN1,
            ],
        };
        let good = algorithms.iter().any(|&a| {
            UnparsedPublicKey::new(a, key.public_key)
                .verify(&message, signature)
                .is_ok()
        });
        if !good {
            return Err("the KDC's signature does not verify".to_string());
        }
        Ok(content.to_vec())
    }

    /// Whether `leaf` is the certificate of the KDC of `realm`, under one of the anchors.
    fn trusted(
        &self,
        leaf: &CertificateDer,
        sent: &[CertificateDer],
        realm: &str,
    ) -> Result<(), String> {
        let anchors: Vec<_> = self
            .anchors
            .iter()
            .filter_map(|a| webpki::anchor_from_trusted_cert(a).ok())
            .collect();
        let certificate = webpki::EndEntityCert::try_from(leaf)
            .map_err(|e| format!("the KDC's certificate: {e}"))?;
        let between: Vec<CertificateDer> = sent
            .iter()
            .filter(|c| *c != leaf)
            .chain(&self.anchors)
            .cloned()
            .collect();
        let now =
            UnixTime::since_unix_epoch(std::time::Duration::from_secs(kdc::now().0.max(0) as u64));
        let chain = |usage: webpki::KeyUsage| {
            certificate
                .verify_for_usage(
                    webpki::ALL_VERIFICATION_ALGS,
                    &anchors,
                    &between,
                    now,
                    usage,
                    None,
                    None,
                )
                .map(|_| ())
                .map_err(|e| format!("the KDC's certificate: {e}"))
        };
        // `pkinit_kdc_hostname`: a certificate of a server of that name stands for the KDC.
        let server = self.kdc_hostname.iter().any(|h| {
            ServerName::try_from(h.as_str())
                .is_ok_and(|n| certificate.verify_is_valid_for_subject_name(&n).is_ok())
        });
        if server {
            return chain(webpki::KeyUsage::server_auth());
        }
        chain(webpki::KeyUsage::required(KP_KDC))?;
        let named = Certificate::read(leaf)
            .and_then(|c| c.principal())
            .is_some_and(|(r, name)| r == realm && name == ["krbtgt", realm]);
        match named {
            true => Ok(()),
            false => Err(format!(
                "the KDC's certificate does not name krbtgt/{realm}@{realm}"
            )),
        }
    }

    /// The key of an `AS-REP` of this enctype, from its `PA-PK-AS-REP`.
    pub fn key(
        &self,
        exchange: &Exchange,
        value: &[u8],
        etype: i32,
        realm: &str,
    ) -> Result<Key, String> {
        let bad = "the KDC's PKINIT reply does not read";
        // `[0]` `DHRepInfo`; the other choice is a key sent under the client's RSA key, which
        // is not asked for.
        let choice = Value::parse(value, der::context(0)).ok_or(bad)?;
        let info = Value::parse(choice.content, der::SEQUENCE).ok_or(bad)?;
        let items = info.items();
        let signed = items.iter().find(|v| v.tag == IMPLICIT_0).ok_or(bad)?;
        let content = self.verified(signed.content, realm)?;
        let data = Value::parse(&content, der::SEQUENCE).ok_or(bad)?;
        if data.get(1).and_then(|v| v.int()) != Some(i64::from(exchange.nonce)) {
            return Err("the KDC's PKINIT reply is to another request".to_string());
        }
        let public = data
            .get(0)
            .filter(|v| v.tag == der::BIT_STRING)
            .ok_or(bad)?;
        let public = public.content.get(1..).ok_or(bad)?;
        let public = Value::parse(public, der::INTEGER).ok_or(bad)?.content;
        let public = BigUint::from_bytes_be(public);
        if public <= BigUint::from(1u32) || public >= &exchange.prime - 1u32 {
            return Err("the KDC's Diffie-Hellman value is not of the group".to_string());
        }
        let shared = public
            .modpow(&exchange.secret, &exchange.prime)
            .to_bytes_be();
        // As long as the prime.
        let width = exchange.prime.bits().div_ceil(8) as usize;
        let mut secret = vec![0; width - shared.len()];
        secret.extend_from_slice(&shared);
        let length = crypto::key_length(etype).ok_or("an enctype not spoken")?;
        Key::new(etype, &octets_to_key(&secret, length))
            .ok_or_else(|| "an enctype not spoken".to_string())
    }
}

/// `octetstring2key` of RFC 4556 3.2.3.1.
fn octets_to_key(secret: &[u8], length: usize) -> Vec<u8> {
    let mut key = Vec::new();
    for counter in 0u8.. {
        if key.len() >= length {
            break;
        }
        let mut input = vec![counter];
        input.extend_from_slice(secret);
        key.extend_from_slice(digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &input).as_ref());
    }
    key.truncate(length);
    key
}

fn digest_of(oid: &[u8]) -> Option<&'static digest::Algorithm> {
    match oid {
        SHA1 => Some(&digest::SHA1_FOR_LEGACY_USE_ONLY),
        SHA256 => Some(&digest::SHA256),
        SHA384 => Some(&digest::SHA384),
        SHA512 => Some(&digest::SHA512),
        _ => None,
    }
}

/// A positive `INTEGER` of any size.
fn unsigned(n: &BigUint) -> Vec<u8> {
    let mut bytes = n.to_bytes_be();
    if bytes[0] >= 0x80 {
        bytes.insert(0, 0);
    }
    der::tlv(der::INTEGER, &bytes)
}

/// A `BIT STRING` of whole bytes.
fn bits(content: &[u8]) -> Vec<u8> {
    der::tlv(der::BIT_STRING, &[&[0], content].concat())
}

/// The parts of an X.509 certificate that CMS and PKINIT name.
struct Certificate<'a> {
    /// As they are encoded.
    issuer: &'a [u8],
    serial: &'a [u8],
    /// The content of the key's bit string.
    public_key: &'a [u8],
    extensions: Option<Value<'a>>,
}

impl<'a> Certificate<'a> {
    fn read(data: &'a [u8]) -> Option<Certificate<'a>> {
        let certificate = Value::parse(data, der::SEQUENCE)?;
        let parts = certificate.items().first()?.items();
        // The version is left out by a certificate of the first one.
        let from = usize::from(parts.first()?.tag == der::context(0));
        let key = parts.get(from + 5)?.items();
        Some(Certificate {
            serial: parts.get(from)?.raw,
            issuer: parts.get(from + 2)?.raw,
            public_key: key.get(1)?.content.get(1..)?,
            extensions: parts
                .iter()
                .find(|v| v.tag == der::context(3))
                .and_then(|v| Value::parse(v.content, der::SEQUENCE)),
        })
    }

    /// The realm and name of the principal the certificate is for.
    fn principal(&self) -> Option<(&'a str, Vec<&'a str>)> {
        for extension in self.extensions?.items() {
            let parts = extension.items();
            if parts.first()?.content != SUBJECT_ALT_NAME {
                continue;
            }
            let names = Value::parse(parts.last()?.content, der::SEQUENCE)?;
            for other in names.items().iter().filter(|n| n.tag == der::context(0)) {
                let other = other.items();
                if other.first()?.content != PKINIT_SAN {
                    continue;
                }
                let name = Value::parse(other.get(1)?.content, der::SEQUENCE)?;
                let parts = name.get(1)?.get(1)?.items();
                return Some((
                    name.get(0)?.text()?,
                    parts.iter().map(Value::text).collect::<Option<_>>()?,
                ));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_grows_to_its_length() {
        let key = octets_to_key(&[1, 2, 3], 32);
        assert_eq!(key.len(), 32);
        assert_eq!(&key[..16], &octets_to_key(&[1, 2, 3], 16)[..]);
        assert_ne!(key[..12], key[20..]);
    }
}
