//! An SSH agent for the key files of `--ssh id=<file>`: it lists them and signs with them on a
//! named pipe only this user may open. RSA and ECDSA sign through CNG, Ed25519 through `ring`.

use crate::api::net::{Listener, Reader, Writer};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use windows_sys::Win32::Security::Cryptography as cng;

const FAILURE: u8 = 5;
const REQUEST_IDENTITIES: u8 = 11;
const IDENTITIES_ANSWER: u8 = 12;
const SIGN_REQUEST: u8 = 13;
const SIGN_RESPONSE: u8 = 14;
/// Sign flags: which hash an RSA signature uses.
const RSA_SHA2_256: u32 = 2;
const RSA_SHA2_512: u32 = 4;

const CURVES: [(&str, usize); 3] = [("nistp256", 32), ("nistp384", 48), ("nistp521", 66)];

enum Secret {
    Rsa {
        e: Vec<u8>,
        n: Vec<u8>,
        p: Vec<u8>,
        q: Vec<u8>,
    },
    Ecdsa {
        /// The index in [`CURVES`].
        curve: usize,
        /// `04 || x || y`.
        point: Vec<u8>,
        d: Vec<u8>,
    },
    Ed25519(Box<Ed25519KeyPair>),
}

struct Key {
    secret: Secret,
    comment: String,
}

// ---- the SSH wire format ----

fn put(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
}

/// A non-negative `mpint`.
fn put_number(out: &mut Vec<u8>, data: &[u8]) {
    let data = unsigned(data);
    if data.first().is_some_and(|b| b & 0x80 != 0) {
        out.extend_from_slice(&(data.len() as u32 + 1).to_be_bytes());
        out.push(0);
        out.extend_from_slice(data);
    } else {
        put(out, data);
    }
}

fn unsigned(data: &[u8]) -> &[u8] {
    let zeros = data.iter().take_while(|&&b| b == 0).count();
    &data[zeros..]
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let (a, b) = self.0.split_at_checked(n).ok_or("truncated")?;
        self.0 = b;
        Ok(a)
    }

    fn number(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes(b.try_into().expect("4 bytes")))
    }

    fn string(&mut self) -> Result<&'a [u8], String> {
        let n = self.number()?;
        self.take(n as usize)
    }

    /// The content of the next DER element, which must have `tag`.
    fn der(&mut self, tag: u8) -> Result<&'a [u8], String> {
        let head = self.take(2)?;
        if head[0] != tag {
            return Err("unexpected DER element".to_string());
        }
        let mut length = usize::from(head[1]);
        if length & 0x80 != 0 {
            let bytes = self.take(length & 0x7f)?;
            if bytes.len() > 3 {
                return Err("DER element too long".to_string());
            }
            length = bytes.iter().fold(0, |n, &b| n << 8 | usize::from(b));
        }
        self.take(length)
    }
}

impl Key {
    fn public(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match &self.secret {
            Secret::Rsa { e, n, .. } => {
                put(&mut out, b"ssh-rsa");
                put_number(&mut out, e);
                put_number(&mut out, n);
            }
            Secret::Ecdsa { curve, point, .. } => {
                let name = CURVES[*curve].0;
                put(&mut out, format!("ecdsa-sha2-{name}").as_bytes());
                put(&mut out, name.as_bytes());
                put(&mut out, point);
            }
            Secret::Ed25519(pair) => {
                put(&mut out, b"ssh-ed25519");
                put(&mut out, pair.public_key().as_ref());
            }
        }
        out
    }

    /// The signature blob: the algorithm and the signature.
    fn sign(&self, data: &[u8], flags: u32) -> Result<Vec<u8>, String> {
        use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, SHA256, SHA384, SHA512, digest};
        let mut out = Vec::new();
        match &self.secret {
            Secret::Rsa { e, n, p, q } => {
                let (name, hash, algorithm) = if flags & RSA_SHA2_512 != 0 {
                    ("rsa-sha2-512", &SHA512, cng::BCRYPT_SHA512_ALGORITHM)
                } else if flags & RSA_SHA2_256 != 0 {
                    ("rsa-sha2-256", &SHA256, cng::BCRYPT_SHA256_ALGORITHM)
                } else {
                    (
                        "ssh-rsa",
                        &SHA1_FOR_LEGACY_USE_ONLY,
                        cng::BCRYPT_SHA1_ALGORITHM,
                    )
                };
                let bits = (n.len() * 8) as u32;
                let mut blob = Vec::new();
                for v in [
                    cng::BCRYPT_RSAPRIVATE_MAGIC,
                    bits,
                    e.len() as u32,
                    n.len() as u32,
                    p.len() as u32,
                    q.len() as u32,
                ] {
                    blob.extend_from_slice(&v.to_le_bytes());
                }
                for part in [e, n, p, q] {
                    blob.extend_from_slice(part);
                }
                let padding = cng::BCRYPT_PKCS1_PADDING_INFO {
                    pszAlgId: algorithm,
                };
                let signature = cng_sign(
                    cng::BCRYPT_RSA_ALG_HANDLE,
                    cng::BCRYPT_RSAPRIVATE_BLOB,
                    &blob,
                    digest(hash, data).as_ref(),
                    Some(&padding),
                )?;
                put(&mut out, name.as_bytes());
                put(&mut out, &signature);
            }
            Secret::Ecdsa { curve, point, d } => {
                let (name, size) = CURVES[*curve];
                let (hash, handle, magic) = match curve {
                    0 => (
                        &SHA256,
                        cng::BCRYPT_ECDSA_P256_ALG_HANDLE,
                        cng::BCRYPT_ECDSA_PRIVATE_P256_MAGIC,
                    ),
                    1 => (
                        &SHA384,
                        cng::BCRYPT_ECDSA_P384_ALG_HANDLE,
                        cng::BCRYPT_ECDSA_PRIVATE_P384_MAGIC,
                    ),
                    _ => (
                        &SHA512,
                        cng::BCRYPT_ECDSA_P521_ALG_HANDLE,
                        cng::BCRYPT_ECDSA_PRIVATE_P521_MAGIC,
                    ),
                };
                let mut blob = Vec::new();
                blob.extend_from_slice(&magic.to_le_bytes());
                blob.extend_from_slice(&(size as u32).to_le_bytes());
                blob.extend_from_slice(&point[1..]);
                let d = unsigned(d);
                blob.resize(blob.len() + size.saturating_sub(d.len()), 0);
                blob.extend_from_slice(d);
                let signature = cng_sign(
                    handle,
                    cng::BCRYPT_ECCPRIVATE_BLOB,
                    &blob,
                    digest(hash, data).as_ref(),
                    None,
                )?;
                let (r, s) = signature.split_at(signature.len() / 2);
                let mut pair = Vec::new();
                put_number(&mut pair, r);
                put_number(&mut pair, s);
                put(&mut out, format!("ecdsa-sha2-{name}").as_bytes());
                put(&mut out, &pair);
            }
            Secret::Ed25519(pair) => {
                put(&mut out, b"ssh-ed25519");
                put(&mut out, pair.sign(data).as_ref());
            }
        }
        Ok(out)
    }
}

/// Imports the private key in `blob` and signs `hash` with it.
fn cng_sign(
    algorithm: cng::BCRYPT_ALG_HANDLE,
    kind: windows_sys::core::PCWSTR,
    blob: &[u8],
    hash: &[u8],
    padding: Option<&cng::BCRYPT_PKCS1_PADDING_INFO>,
) -> Result<Vec<u8>, String> {
    let mut key: cng::BCRYPT_KEY_HANDLE = std::ptr::null_mut();
    // SAFETY: `blob` is a key blob of the given size; the handle is destroyed below.
    let status = unsafe {
        cng::BCryptImportKeyPair(
            algorithm,
            std::ptr::null_mut(),
            kind,
            &mut key,
            blob.as_ptr(),
            blob.len() as u32,
            0,
        )
    };
    if status != 0 {
        return Err(format!("the key was refused (status {status:#x})"));
    }
    let info = padding.map_or(std::ptr::null(), |p| std::ptr::from_ref(p).cast());
    let flags = if padding.is_some() {
        cng::BCRYPT_PAD_PKCS1
    } else {
        0
    };
    let mut signature = vec![0u8; 2048];
    let mut length = 0;
    // SAFETY: buffers of the given sizes; `info` matches the flags.
    let status = unsafe {
        cng::BCryptSignHash(
            key,
            info,
            hash.as_ptr(),
            hash.len() as u32,
            signature.as_mut_ptr(),
            signature.len() as u32,
            &mut length,
            flags,
        )
    };
    // SAFETY: imported above.
    unsafe { cng::BCryptDestroyKey(key) };
    if status != 0 {
        return Err(format!("signing failed (status {status:#x})"));
    }
    signature.truncate(length as usize);
    Ok(signature)
}

// ---- key files ----

fn ed25519(seed: &[u8]) -> Result<Secret, String> {
    Ed25519KeyPair::from_seed_unchecked(seed)
        .map(|p| Secret::Ed25519(Box::new(p)))
        .map_err(|e| format!("Ed25519: {e}"))
}

fn ecdsa(curve: &[u8], point: &[u8], d: &[u8]) -> Result<Secret, String> {
    let curve = CURVES
        .iter()
        .position(|c| c.0.as_bytes() == curve)
        .ok_or("unsupported curve")?;
    if point.len() != 1 + 2 * CURVES[curve].1 || point[0] != 4 {
        return Err("unsupported public key".to_string());
    }
    Ok(Secret::Ecdsa {
        curve,
        point: point.to_vec(),
        d: d.to_vec(),
    })
}

/// The `openssh-key-v1` format of `ssh-keygen`.
fn openssh(data: &[u8]) -> Result<Vec<Key>, String> {
    let mut c = Cursor(data);
    if c.take(15)? != b"openssh-key-v1\0" {
        return Err("not an OpenSSH private key".to_string());
    }
    let cipher = c.string()?;
    if cipher != b"none" {
        return Err("this private key is passphrase protected".to_string());
    }
    c.string()?;
    c.string()?;
    let count = c.number()?;
    for _ in 0..count {
        c.string()?;
    }
    let mut c = Cursor(c.string()?);
    if c.number()? != c.number()? {
        return Err("corrupted key".to_string());
    }
    let mut keys = Vec::new();
    for _ in 0..count {
        let kind = c.string()?;
        let secret = if kind == b"ssh-ed25519" {
            c.string()?;
            let pair = c.string()?;
            ed25519(pair.get(..32).ok_or("truncated")?)?
        } else if kind == b"ssh-rsa" {
            let n = unsigned(c.string()?).to_vec();
            let e = unsigned(c.string()?).to_vec();
            c.string()?; // d
            c.string()?; // q^-1 mod p
            let p = unsigned(c.string()?).to_vec();
            let q = unsigned(c.string()?).to_vec();
            Secret::Rsa { e, n, p, q }
        } else if kind.starts_with(b"ecdsa-sha2-") {
            let curve = c.string()?;
            let point = c.string()?;
            let d = c.string()?;
            ecdsa(curve, point, d)?
        } else {
            let kind = String::from_utf8_lossy(kind);
            return Err(format!("unsupported key type {kind}"));
        };
        let comment = String::from_utf8_lossy(c.string()?).into_owned();
        keys.push(Key { secret, comment });
    }
    Ok(keys)
}

/// PKCS#1 `RSAPrivateKey`.
fn pkcs1(data: &[u8]) -> Result<Secret, String> {
    let mut c = Cursor(Cursor(data).der(0x30)?);
    c.der(2)?; // version
    let mut next = || c.der(2).map(|v| unsigned(v).to_vec());
    let n = next()?;
    let e = next()?;
    next()?; // d
    let p = next()?;
    let q = next()?;
    Ok(Secret::Rsa { e, n, p, q })
}

const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
const OID_P521: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x23];
const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_ED25519: &[u8] = &[0x2b, 0x65, 0x70];

fn curve_of(oid: &[u8]) -> Result<&'static [u8], String> {
    match oid {
        OID_P256 => Ok(b"nistp256"),
        OID_P384 => Ok(b"nistp384"),
        OID_P521 => Ok(b"nistp521"),
        _ => Err("unsupported curve".to_string()),
    }
}

/// SEC1 `ECPrivateKey`; the curve is inside, or given by what wraps it.
fn sec1(data: &[u8], outer: Option<&[u8]>) -> Result<Secret, String> {
    let mut c = Cursor(Cursor(data).der(0x30)?);
    c.der(2)?; // version
    let d = c.der(4)?;
    let mut curve = outer;
    if c.0.first() == Some(&0xa0) {
        curve = Some(Cursor(c.der(0xa0)?).der(6)?);
    }
    let public = Cursor(c.der(0xa1)?).der(3)?;
    let curve = curve_of(curve.ok_or("the key names no curve")?)?;
    ecdsa(curve, public.get(1..).unwrap_or_default(), d)
}

/// PKCS#8 `PrivateKeyInfo`.
fn pkcs8(data: &[u8]) -> Result<Secret, String> {
    let mut c = Cursor(Cursor(data).der(0x30)?);
    c.der(2)?; // version
    let mut algorithm = Cursor(c.der(0x30)?);
    let kind = algorithm.der(6)?;
    let inner = c.der(4)?;
    match kind {
        OID_RSA => pkcs1(inner),
        OID_EC => sec1(inner, Some(algorithm.der(6)?)),
        OID_ED25519 => ed25519(Cursor(inner).der(4)?),
        _ => Err("unsupported key type".to_string()),
    }
}

/// The keys of a private key file, as `ssh-add` reads it.
fn parse(text: &str, file: &str) -> Result<Vec<Key>, String> {
    let mut lines = text.lines().map(str::trim);
    let label = lines
        .by_ref()
        .find_map(|l| l.strip_prefix("-----BEGIN ")?.strip_suffix("-----"))
        .ok_or("not a private key")?;
    let mut body = String::new();
    for line in lines.take_while(|l| !l.starts_with("-----END ")) {
        if line.starts_with("Proc-Type:") && line.contains("ENCRYPTED") {
            return Err("this private key is passphrase protected".to_string());
        }
        body.push_str(line);
    }
    let data = crate::registry::unbase64(&body).ok_or("corrupted key")?;
    let one = |secret| {
        let comment = file.to_string();
        vec![Key { secret, comment }]
    };
    match label {
        "OPENSSH PRIVATE KEY" => openssh(&data),
        "RSA PRIVATE KEY" => pkcs1(&data).map(one),
        "EC PRIVATE KEY" => sec1(&data, None).map(one),
        "PRIVATE KEY" => pkcs8(&data).map(one),
        "ENCRYPTED PRIVATE KEY" => Err("this private key is passphrase protected".to_string()),
        other => Err(format!("unsupported key: {other}")),
    }
}

// ---- the agent ----

fn answer(keys: &[Key], request: &[u8]) -> Vec<u8> {
    let mut c = Cursor(request);
    match c.take(1).map(|t| t[0]) {
        Ok(REQUEST_IDENTITIES) => {
            let mut out = vec![IDENTITIES_ANSWER];
            out.extend_from_slice(&(keys.len() as u32).to_be_bytes());
            for k in keys {
                put(&mut out, &k.public());
                put(&mut out, k.comment.as_bytes());
            }
            out
        }
        Ok(SIGN_REQUEST) => {
            let signed = (|| {
                let public = c.string()?;
                let data = c.string()?;
                let flags = c.number()?;
                let key = keys
                    .iter()
                    .find(|k| k.public() == public)
                    .ok_or("no such key")?;
                key.sign(data, flags)
            })();
            match signed {
                Ok(signature) => {
                    let mut out = vec![SIGN_RESPONSE];
                    put(&mut out, &signature);
                    out
                }
                Err(e) => {
                    eprintln!("[loader] warning: ssh agent: {e}");
                    vec![FAILURE]
                }
            }
        }
        _ => vec![FAILURE],
    }
}

/// Serves the keys of `files` for as long as this process lives; returns the pipe of the agent.
pub fn serve(files: &[&Path]) -> Result<String, String> {
    let mut keys = Vec::new();
    for file in files {
        let failed = |e: String| format!("{}: {e}", file.display());
        let text = std::fs::read_to_string(file).map_err(|e| failed(e.to_string()))?;
        keys.extend(parse(&text, &file.display().to_string()).map_err(failed)?);
    }
    static AGENTS: AtomicU32 = AtomicU32::new(0);
    let pipe = format!(
        r"\\.\pipe\elfo-ssh-agent-{}-{}",
        std::process::id(),
        AGENTS.fetch_add(1, Ordering::Relaxed)
    );
    let mut listener = Listener::open(&format!("npipe://{pipe}"))?;
    let keys = Arc::new(keys);
    std::thread::spawn(move || {
        while let Ok(stream) = listener.accept() {
            let keys = keys.clone();
            std::thread::spawn(move || {
                let (mut input, mut output) = (Reader(stream.clone()), Writer(stream));
                let mut length = [0u8; 4];
                while input.read_exact(&mut length).is_ok() {
                    let length = u32::from_be_bytes(length) as usize;
                    // OpenSSH's bound on a message.
                    if length > 256 << 10 {
                        break;
                    }
                    let mut request = vec![0; length];
                    if input.read_exact(&mut request).is_err() {
                        break;
                    }
                    let mut reply = Vec::new();
                    put(&mut reply, &answer(&keys, &request));
                    if output.write_all(&reply).is_err() {
                        break;
                    }
                }
            });
        }
    });
    Ok(pipe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{self, UnparsedPublicKey};

    /// A folder with a key `ssh-keygen` made; `None` without `ssh-keygen`.
    fn generated(args: &[&str]) -> Option<(std::path::PathBuf, Vec<Key>)> {
        static N: AtomicU32 = AtomicU32::new(0);
        let folder = std::env::temp_dir().join(format!(
            "elfo-key-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&folder).ok()?;
        let file = folder.join("key");
        let made = std::process::Command::new("ssh-keygen")
            .args(["-q", "-N", "", "-C", "a test"])
            .args(args)
            .arg("-f")
            .arg(&file)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            return None;
        }
        let text = std::fs::read_to_string(&file).expect("the key");
        let keys = parse(&text, "key").expect("parse");
        Some((folder, keys))
    }

    /// Asks `ssh-keygen` for nothing: the signature is checked with the public key, by `ring`.
    fn check(key: &Key, flags: u32, algorithm: &str) {
        let public = key.public();
        let signature = key.sign(b"what is signed", flags).expect("sign");
        let mut s = Cursor(&signature);
        assert_eq!(s.string().expect("name"), algorithm.as_bytes());
        let signature = s.string().expect("signature");
        let mut p = Cursor(&public);
        p.string().expect("type");
        let verified = match &key.secret {
            Secret::Rsa { .. } => {
                let e = unsigned(p.string().expect("e"));
                let n = unsigned(p.string().expect("n"));
                let how: &signature::RsaParameters = match algorithm {
                    "rsa-sha2-512" => &signature::RSA_PKCS1_2048_8192_SHA512,
                    "rsa-sha2-256" => &signature::RSA_PKCS1_2048_8192_SHA256,
                    _ => &signature::RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY,
                };
                signature::RsaPublicKeyComponents { n, e }.verify(how, b"what is signed", signature)
            }
            Secret::Ecdsa { curve, point, .. } => {
                let size = CURVES[*curve].1;
                let mut fixed = Vec::new();
                let mut pair = Cursor(signature);
                for _ in 0..2 {
                    let v = unsigned(pair.string().expect("r, s"));
                    fixed.resize(fixed.len() + size - v.len(), 0);
                    fixed.extend_from_slice(v);
                }
                let how: &dyn signature::VerificationAlgorithm = match curve {
                    0 => &signature::ECDSA_P256_SHA256_FIXED,
                    1 => &signature::ECDSA_P384_SHA384_FIXED,
                    // `ring` has no P-521: that CNG took the key and signed is what is seen.
                    _ => return,
                };
                UnparsedPublicKey::new(how, point).verify(b"what is signed", &fixed)
            }
            Secret::Ed25519(pair) => {
                UnparsedPublicKey::new(&signature::ED25519, pair.public_key().as_ref())
                    .verify(b"what is signed", signature)
            }
        };
        assert!(verified.is_ok(), "{algorithm}");
    }

    #[test]
    fn keys_of_ssh_keygen_sign() {
        let cases: [(&[&str], &str); 7] = [
            (&["-t", "ed25519"], "ssh-ed25519"),
            (&["-t", "rsa", "-b", "2048"], "ssh-rsa"),
            (&["-t", "rsa", "-b", "3072", "-m", "PEM"], "ssh-rsa"),
            (&["-t", "rsa", "-b", "2048", "-m", "PKCS8"], "ssh-rsa"),
            (&["-t", "ecdsa", "-b", "256"], "ecdsa-sha2-nistp256"),
            (
                &["-t", "ecdsa", "-b", "384", "-m", "PEM"],
                "ecdsa-sha2-nistp384",
            ),
            (
                &["-t", "ecdsa", "-b", "521", "-m", "PKCS8"],
                "ecdsa-sha2-nistp521",
            ),
        ];
        for (args, algorithm) in cases {
            let Some((folder, keys)) = generated(args) else {
                return;
            };
            let key = &keys[0];
            // The same public key `ssh-keygen` wrote beside it.
            let line = std::fs::read_to_string(folder.join("key.pub")).expect("the public key");
            let written = line.split_whitespace().nth(1).expect("base64");
            let written = crate::registry::unbase64(written).expect("base64");
            assert_eq!(key.public(), written, "{args:?}");
            if algorithm == "ssh-rsa" {
                check(key, 0, "ssh-rsa");
                check(key, RSA_SHA2_256, "rsa-sha2-256");
                check(key, RSA_SHA2_512, "rsa-sha2-512");
            } else {
                check(key, 0, algorithm);
            }
            let _ = std::fs::remove_dir_all(folder);
        }
    }

    #[test]
    fn an_encrypted_key_is_refused() {
        let text =
            "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n";
        assert!(parse(text, "k").is_err_and(|e| e.contains("passphrase")));
    }
}
