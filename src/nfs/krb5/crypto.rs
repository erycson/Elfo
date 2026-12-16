//! The enctypes of Kerberos that Linux speaks: aes-cts-hmac-sha1-96 (RFC 3961 and 3962),
//! aes-cts-hmac-sha2 (RFC 8009) and camellia-cts-cmac (RFC 6803). The AES blocks are those of
//! Windows (CNG), the Camellia ones those of `camellia` and the hashes those of `ring`; what is
//! here is how Kerberos puts them together.

use camellia::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use camellia::{Camellia128, Camellia256};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_AES_CBC_ALG_HANDLE, BCRYPT_KEY_HANDLE, BCryptDecrypt, BCryptDestroyKey, BCryptEncrypt,
    BCryptGenerateSymmetricKey,
};

const BLOCK: usize = 16;

pub const AES128_SHA1: i32 = 17;
pub const AES256_SHA1: i32 = 18;
pub const AES128_SHA256: i32 = 19;
pub const AES256_SHA384: i32 = 20;
pub const CAMELLIA128: i32 = 25;
pub const CAMELLIA256: i32 = 26;

/// The enctypes spoken, in the order MIT prefers them.
pub const SUPPORTED: [i32; 6] = [
    AES256_SHA1,
    AES128_SHA1,
    AES256_SHA384,
    AES128_SHA256,
    CAMELLIA128,
    CAMELLIA256,
];

/// The names `krb5.conf` gives them.
pub fn named(name: &str) -> &'static [i32] {
    match name.to_ascii_lowercase().as_str() {
        "aes256-cts-hmac-sha1-96" | "aes256-cts" | "aes256-sha1" => &[AES256_SHA1],
        "aes128-cts-hmac-sha1-96" | "aes128-cts" | "aes128-sha1" => &[AES128_SHA1],
        "aes256-cts-hmac-sha384-192" | "aes256-sha2" => &[AES256_SHA384],
        "aes128-cts-hmac-sha256-128" | "aes128-sha2" => &[AES128_SHA256],
        "camellia256-cts-cmac" | "camellia256-cts" => &[CAMELLIA256],
        "camellia128-cts-cmac" | "camellia128-cts" => &[CAMELLIA128],
        "aes" => &[AES256_SHA1, AES128_SHA1, AES256_SHA384, AES128_SHA256],
        "camellia" => &[CAMELLIA256, CAMELLIA128],
        _ => &[],
    }
}

/// The length of a key, `None` for an enctype not spoken.
pub fn key_length(etype: i32) -> Option<usize> {
    match etype {
        AES128_SHA1 | AES128_SHA256 | CAMELLIA128 => Some(16),
        AES256_SHA1 | AES256_SHA384 | CAMELLIA256 => Some(32),
        _ => None,
    }
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system's random numbers");
    bytes
}

/// A block cipher with its key.
enum Cipher {
    Aes(Aes),
    Camellia128(Box<Camellia128>),
    Camellia256(Box<Camellia256>),
}

impl Cipher {
    fn of(etype: i32, key: &[u8]) -> Cipher {
        match etype {
            CAMELLIA128 => Cipher::Camellia128(Box::new(
                Camellia128::new_from_slice(key).expect("a key of 16 bytes"),
            )),
            CAMELLIA256 => Cipher::Camellia256(Box::new(
                Camellia256::new_from_slice(key).expect("a key of 32 bytes"),
            )),
            _ => Cipher::Aes(Aes::new(key)),
        }
    }

    /// CBC with a zero vector over whole blocks. On one block it is the cipher itself.
    fn cbc(&self, data: &[u8], encrypt: bool) -> Vec<u8> {
        debug_assert!(data.len().is_multiple_of(BLOCK));
        match self {
            Cipher::Aes(aes) => aes.cbc(data, encrypt),
            Cipher::Camellia128(c) => chain(&**c, data, encrypt),
            Cipher::Camellia256(c) => chain(&**c, data, encrypt),
        }
    }

    /// CBC with ciphertext stealing as Kerberos does it (the last two blocks always swapped),
    /// of at least one block.
    fn cts_encrypt(&self, data: &[u8]) -> Vec<u8> {
        let mut padded = data.to_vec();
        padded.resize(data.len().next_multiple_of(BLOCK), 0);
        let mut out = self.cbc(&padded, true);
        if data.len() > BLOCK {
            let last = out.len() - BLOCK;
            let (head, tail) = out.split_at_mut(last);
            head[last - BLOCK..].swap_with_slice(tail);
            out.truncate(data.len());
        }
        out
    }

    fn cts_decrypt(&self, data: &[u8]) -> Vec<u8> {
        if data.len() <= BLOCK {
            return self.cbc(data, false);
        }
        // The whole block before the short one is the last block of the CBC.
        let tail = (data.len() - 1) % BLOCK + 1;
        let full = data.len() - tail - BLOCK;
        let last = self.cbc(&data[full..full + BLOCK], false);
        let mut before = data[full + BLOCK..].to_vec();
        before.extend_from_slice(&last[tail..]);
        let mut cbc = data[..full].to_vec();
        cbc.extend_from_slice(&before);
        cbc.extend_from_slice(&data[full..full + BLOCK]);
        let mut out = self.cbc(&cbc, false);
        out.truncate(data.len());
        out
    }

    /// CMAC (RFC 4493) of the parts together.
    fn cmac(&self, parts: &[&[u8]]) -> Vec<u8> {
        // The subkeys double the encryption of the zero block in the field of the cipher.
        let double = |v: u128| (v << 1) ^ (0x87 * (v >> 127));
        let number = |b: &[u8]| u128::from_be_bytes(b.try_into().expect("a block"));
        let k1 = double(number(&self.cbc(&[0; BLOCK], true)));
        let mut data = parts.concat();
        let subkey = if !data.is_empty() && data.len().is_multiple_of(BLOCK) {
            k1
        } else {
            data.push(0x80);
            data.resize(data.len().next_multiple_of(BLOCK), 0);
            double(k1)
        };
        let last = data.len() - BLOCK;
        let masked = number(&data[last..]) ^ subkey;
        data[last..].copy_from_slice(&masked.to_be_bytes());
        self.cbc(&data, true).split_off(last)
    }
}

fn chain(
    cipher: &(
         impl BlockCipherEncrypt<BlockSize = camellia::cipher::consts::U16>
         + BlockCipherDecrypt<BlockSize = camellia::cipher::consts::U16>
     ),
    data: &[u8],
    encrypt: bool,
) -> Vec<u8> {
    let mut vector = [0u8; BLOCK];
    let mut out = Vec::with_capacity(data.len());
    for &input in data.as_chunks::<BLOCK>().0 {
        let mut block = Array::from(input);
        if encrypt {
            block.iter_mut().zip(vector).for_each(|(b, v)| *b ^= v);
            cipher.encrypt_block(&mut block);
            vector = block.into();
        } else {
            cipher.decrypt_block(&mut block);
            block.iter_mut().zip(vector).for_each(|(b, v)| *b ^= v);
            vector = input;
        }
        out.extend_from_slice(&block);
    }
    out
}

/// An AES key of CNG.
struct Aes(BCRYPT_KEY_HANDLE);

impl Aes {
    fn new(key: &[u8]) -> Aes {
        let mut handle = std::ptr::null_mut();
        // SAFETY: a pseudo-handle of the algorithm, a key of the length given, and CNG allocates
        // the object.
        let status = unsafe {
            BCryptGenerateSymmetricKey(
                BCRYPT_AES_CBC_ALG_HANDLE,
                &mut handle,
                std::ptr::null_mut(),
                0,
                key.as_ptr(),
                key.len() as u32,
                0,
            )
        };
        assert!(status >= 0, "AES key: {status:#x}");
        Aes(handle)
    }

    /// CBC with a zero vector over whole blocks. On one block it is the cipher itself.
    fn cbc(&self, data: &[u8], encrypt: bool) -> Vec<u8> {
        debug_assert!(data.len().is_multiple_of(BLOCK));
        let mut iv = [0u8; BLOCK];
        let mut out = vec![0u8; data.len()];
        let mut written = 0;
        let run = if encrypt {
            BCryptEncrypt
        } else {
            BCryptDecrypt
        };
        // SAFETY: a live key; input, vector and output of the lengths given; no padding.
        let status = unsafe {
            run(
                self.0,
                data.as_ptr(),
                data.len() as u32,
                std::ptr::null(),
                iv.as_mut_ptr(),
                BLOCK as u32,
                out.as_mut_ptr(),
                out.len() as u32,
                &mut written,
                0,
            )
        };
        assert!(
            status >= 0 && written as usize == data.len(),
            "AES: {status:#x}"
        );
        out
    }
}

impl Drop for Aes {
    fn drop(&mut self) {
        // SAFETY: created by `BCryptGenerateSymmetricKey`, destroyed once.
        unsafe { BCryptDestroyKey(self.0) };
    }
}

/// `n-fold` of RFC 3961: `input` stretched or shrunk to `size` bytes.
fn n_fold(input: &[u8], size: usize) -> Vec<u8> {
    let length = input.len();
    let (mut a, mut b) = (size, length);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let lcm = size / a * length;
    let mut out = vec![0u8; size];
    let mut carry = 0u32;
    for i in (0..lcm).rev() {
        // The most significant bit of this byte in the input, rotated 13 bits each repetition.
        let bit = ((length << 3) - 1
            + ((length << 3) + 13) * (i / length)
            + ((length - i % length) << 3))
            % (length << 3);
        let high = u32::from(input[(length - 1 - (bit >> 3)) % length]);
        let low = u32::from(input[(length - (bit >> 3)) % length]);
        carry += (high << 8 | low) >> ((bit & 7) + 1) & 0xFF;
        carry += u32::from(out[i % size]);
        out[i % size] = carry as u8;
        carry >>= 8;
    }
    for byte in out.iter_mut().rev() {
        carry += u32::from(*byte);
        *byte = carry as u8;
        carry >>= 8;
    }
    out
}

/// `DK` of RFC 3961.
fn derive_sha1(key: &[u8], constant: &[u8]) -> Vec<u8> {
    let aes = Cipher::Aes(Aes::new(key));
    let mut block = n_fold(constant, BLOCK);
    let mut out = Vec::new();
    while out.len() < key.len() {
        block = aes.cbc(&block, true);
        out.extend_from_slice(&block);
    }
    out.truncate(key.len());
    out
}

fn mac(algorithm: hmac::Algorithm, key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let key = hmac::Key::new(algorithm, key);
    let mut context = hmac::Context::with_key(&key);
    for part in parts {
        context.update(part);
    }
    context.sign().as_ref().to_vec()
}

/// `KDF-FEEDBACK-CMAC` of RFC 6803.
fn derive_cmac(cipher: &Cipher, constant: &[u8], length: usize) -> Vec<u8> {
    let mut block = vec![0; BLOCK];
    let mut out = Vec::new();
    for i in 1u32.. {
        if out.len() >= length {
            break;
        }
        block = cipher.cmac(&[
            &block,
            &i.to_be_bytes(),
            constant,
            &[0],
            &(length as u32 * 8).to_be_bytes(),
        ]);
        out.extend_from_slice(&block);
    }
    out.truncate(length);
    out
}

/// The keys of one usage and how long its checksums are.
struct Keys {
    /// `None`: the checksums are the CMAC of Camellia.
    hash: Option<hmac::Algorithm>,
    /// Encryption.
    ke: Vec<u8>,
    /// Integrity of encrypted data.
    ki: Vec<u8>,
    /// Checksums.
    kc: Vec<u8>,
    mac: usize,
    sha2: bool,
}

impl Keys {
    fn sign(&self, etype: i32, key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
        match self.hash {
            Some(hash) => mac(hash, key, parts),
            None => Cipher::of(etype, key).cmac(parts),
        }
    }
}

/// A protocol key with its enctype.
#[derive(Clone, PartialEq)]
pub struct Key {
    pub etype: i32,
    pub bytes: Vec<u8>,
}

/// The key bytes are not printed.
impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Key(enctype {})", self.etype)
    }
}

impl Key {
    /// `None`: an enctype not spoken, or a key of the wrong length.
    pub fn new(etype: i32, bytes: &[u8]) -> Option<Key> {
        (key_length(etype) == Some(bytes.len())).then(|| Key {
            etype,
            bytes: bytes.to_vec(),
        })
    }

    /// A key of its own for one exchange, of the same enctype.
    pub fn fresh(etype: i32) -> Option<Key> {
        Key::new(etype, &random::<32>()[..key_length(etype)?])
    }

    fn keys(&self, usage: u32) -> Keys {
        let constant = |tag: u8| {
            let mut c = usage.to_be_bytes().to_vec();
            c.push(tag);
            c
        };
        match self.etype {
            AES128_SHA1 | AES256_SHA1 => Keys {
                hash: Some(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY),
                ke: derive_sha1(&self.bytes, &constant(0xAA)),
                ki: derive_sha1(&self.bytes, &constant(0x55)),
                kc: derive_sha1(&self.bytes, &constant(0x99)),
                mac: 12,
                sha2: false,
            },
            CAMELLIA128 | CAMELLIA256 => {
                let cipher = Cipher::of(self.etype, &self.bytes);
                let derive = |tag: u8| derive_cmac(&cipher, &constant(tag), self.bytes.len());
                Keys {
                    hash: None,
                    ke: derive(0xAA),
                    ki: derive(0x55),
                    kc: derive(0x99),
                    mac: BLOCK,
                    sha2: false,
                }
            }
            _ => {
                let (hash, mac_length) = match self.etype {
                    AES128_SHA256 => (hmac::HMAC_SHA256, 16),
                    _ => (hmac::HMAC_SHA384, 24),
                };
                // KDF-HMAC-SHA2: one block of the hash is enough for every length asked.
                let kdf = |tag: u8, length: usize| {
                    let bits = (length as u32 * 8).to_be_bytes();
                    let mut out = mac(
                        hash,
                        &self.bytes,
                        &[&1u32.to_be_bytes(), &constant(tag), &[0], &bits],
                    );
                    out.truncate(length);
                    out
                };
                Keys {
                    hash: Some(hash),
                    ke: kdf(0xAA, self.bytes.len()),
                    ki: kdf(0x55, mac_length),
                    kc: kdf(0x99, mac_length),
                    mac: mac_length,
                    sha2: true,
                }
            }
        }
    }

    /// Encrypts after a random confounder and appends the integrity tag.
    pub fn encrypt(&self, usage: u32, plain: &[u8]) -> Vec<u8> {
        self.seal(usage, &random::<BLOCK>(), plain)
    }

    fn seal(&self, usage: u32, confounder: &[u8], plain: &[u8]) -> Vec<u8> {
        let keys = self.keys(usage);
        let data = [confounder, plain].concat();
        let mut out = Cipher::of(self.etype, &keys.ke).cts_encrypt(&data);
        // SHA-1 and CMAC sign the plain text; SHA-2 the zero vector and the cipher text.
        let mut tag = if keys.sha2 {
            keys.sign(self.etype, &keys.ki, &[&[0; BLOCK], &out])
        } else {
            keys.sign(self.etype, &keys.ki, &[&data])
        };
        tag.truncate(keys.mac);
        out.extend_from_slice(&tag);
        out
    }

    /// `None`: not encrypted with this key for this usage.
    pub fn decrypt(&self, usage: u32, cipher: &[u8]) -> Option<Vec<u8>> {
        let keys = self.keys(usage);
        let n = cipher.len().checked_sub(keys.mac)?;
        if n < BLOCK {
            return None;
        }
        let (cipher, tag) = cipher.split_at(n);
        let data = Cipher::of(self.etype, &keys.ke).cts_decrypt(cipher);
        let want = if keys.sha2 {
            keys.sign(self.etype, &keys.ki, &[&[0; BLOCK], cipher])
        } else {
            keys.sign(self.etype, &keys.ki, &[&data])
        };
        same(&want[..keys.mac], tag).then(|| data[BLOCK..].to_vec())
    }

    /// The bytes [`Key::encrypt`] adds to what it encrypts.
    #[cfg(test)]
    pub fn overhead(&self) -> usize {
        BLOCK
            + match self.etype {
                AES128_SHA256 | CAMELLIA128 | CAMELLIA256 => 16,
                AES256_SHA384 => 24,
                _ => 12,
            }
    }

    /// The keyed checksum of this enctype.
    pub fn checksum(&self, usage: u32, data: &[u8]) -> Vec<u8> {
        let keys = self.keys(usage);
        let mut tag = keys.sign(self.etype, &keys.kc, &[data]);
        tag.truncate(keys.mac);
        tag
    }

    pub fn verify(&self, usage: u32, data: &[u8], checksum: &[u8]) -> bool {
        same(&self.checksum(usage, data), checksum)
    }

    /// The number of that checksum in messages.
    pub fn checksum_type(&self) -> i64 {
        match self.etype {
            AES128_SHA1 => 15,
            AES256_SHA1 => 16,
            AES128_SHA256 => 19,
            CAMELLIA128 => 17,
            CAMELLIA256 => 18,
            _ => 20,
        }
    }
}

/// Compares without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }

    /// RFC 3961, appendix A.1.
    #[test]
    fn n_fold_vectors() {
        for (input, size, want) in [
            ("012345", 8, "be072631276b1955"),
            ("password", 7, "78a07b6caf85fa"),
            ("Rough Consensus, and Running Code", 8, "bb6ed30870b7f0e0"),
            ("password", 21, "59e4a8ca7c0385c3c37b3f6d2000247cb6e6bd5b3e"),
            ("kerberos", 8, "6b65726265726f73"),
            ("kerberos", 16, "6b65726265726f737b9b5b2b93132b93"),
        ] {
            assert_eq!(n_fold(input.as_bytes(), size), hex(want), "{input} {size}");
        }
    }

    /// RFC 3962, appendix B: the keys made from a password.
    #[test]
    fn string_to_key_vectors() {
        for (iterations, want128, want256) in [
            (
                1,
                "42263c6e89f4fc28b8df68ee09799f15",
                "fe697b52bc0d3ce14432ba036a92e65bbb52280990a2fa27883998d72af30161",
            ),
            (
                2,
                "c651bf29e2300ac27fa469d693bdda13",
                "a2e16d16b36069c135d5e9d2e25f896102685618b95914b467c67622225824ff",
            ),
            (
                1200,
                "4c01cd46d632d01e6dbe230a01ed642a",
                "55a6ac740ad17b4846941051e1e8b0a7548d93b0ab30a8bc3ff16280382b8c2a",
            ),
        ] {
            for (length, want) in [(16, want128), (32, want256)] {
                let mut key = vec![0u8; length];
                ring::pbkdf2::derive(
                    ring::pbkdf2::PBKDF2_HMAC_SHA1,
                    std::num::NonZeroU32::new(iterations).expect("not zero"),
                    b"ATHENA.MIT.EDUraeburn",
                    b"password",
                    &mut key,
                );
                assert_eq!(derive_sha1(&key, b"kerberos"), hex(want), "{iterations}");
            }
        }
    }

    /// RFC 3962, appendix B: ciphertext stealing.
    #[test]
    fn cts_vectors() {
        let aes = Cipher::Aes(Aes::new(b"chicken teriyaki"));
        let text = b"I would like the General Gau's Chicken, please, and wonton soup.";
        for (length, want) in [
            (17, "c6353568f2bf8cb4d8a580362da7ff7f 97"),
            (
                31,
                "fc00783e0efdb2c1d445d4c8eff7ed22 97687268d6ecccc0c07b25e25ecfe5",
            ),
            (
                32,
                "39312523a78662d5be7fcbcc98ebf5a8 97687268d6ecccc0c07b25e25ecfe584",
            ),
            (
                47,
                "97687268d6ecccc0c07b25e25ecfe584 b3fffd940c16a18c1b5549d2f838029e \
                 39312523a78662d5be7fcbcc98ebf5",
            ),
            (
                48,
                "97687268d6ecccc0c07b25e25ecfe584 9dad8bbb96c4cdc03bc103e1a194bbd8 \
                 39312523a78662d5be7fcbcc98ebf5a8",
            ),
            (
                64,
                "97687268d6ecccc0c07b25e25ecfe584 39312523a78662d5be7fcbcc98ebf5a8 \
                 4807efe836ee89a526730dbc2f7bc840 9dad8bbb96c4cdc03bc103e1a194bbd8",
            ),
        ] {
            let out = aes.cts_encrypt(&text[..length]);
            assert_eq!(out, hex(want), "{length}");
            assert_eq!(aes.cts_decrypt(&out), &text[..length], "{length}");
        }
    }

    /// RFC 4493 over AES and the key derivation of RFC 6803 over Camellia, section 10.
    #[test]
    fn camellia_vectors() {
        let aes = Cipher::Aes(Aes::new(&hex("2b7e151628aed2a6abf7158809cf4f3c")));
        assert_eq!(aes.cmac(&[]), hex("bb1d6929e95937287fa37d129b756746"));
        assert_eq!(
            aes.cmac(&[&hex("6bc1bee22e409f96e93d7e117393172a")]),
            hex("070a16b46b4d4144f79bdd9dd04a287c")
        );
        let key = Key::new(CAMELLIA128, &hex("57d0297298ffd9d35de5a47fb4bde24b")).expect("a key");
        let keys = key.keys(2);
        assert_eq!(keys.kc, hex("d155775a209d05f02b38d42a389e5a56"));
        assert_eq!(keys.ke, hex("64df83f85a532f17577d8c37035796ab"));
        assert_eq!(keys.ki, hex("3e4fbdf30fb8259c425cb6c96f1f4635"));
    }

    /// RFC 8009, appendix A.
    #[test]
    fn sha2_vectors() {
        let plain = hex("000102030405060708090a0b0c0d0e0f1011121314");
        for (etype, base, ke, ki, kc, checksum) in [
            (
                AES128_SHA256,
                "3705d96080c17728a0e800eab6e0d23c",
                "9b197dd1e8c5609d6e67c3e37c62c72e",
                "9fda0e56ab2d85e1569a688696c26a6c",
                "b31a018a48f54776f403e9a396325dc3",
                "d78367186643d67b411cba9139fc1dee",
            ),
            (
                AES256_SHA384,
                "6d404d37faf79f9df0d33568d320669800eb4836472ea8a026d16b7182460c52",
                "56ab22bee63d82d7bc5227f6773f8ea7a5eb1c825160c38312980c442e5c7e49",
                "69b16514e3cd8e56b82010d5c73012b622c4d00ffc23ed1f",
                "ef5718be86cc84963d8bbb5031e9f5c4ba41f28faf69e73d",
                "45ee791567eefca37f4ac1e0222de80d43c3bfa06699672a",
            ),
        ] {
            let key = Key::new(etype, &hex(base)).expect("a key");
            let keys = key.keys(2);
            assert_eq!(keys.ke, hex(ke), "{etype}");
            assert_eq!(keys.ki, hex(ki), "{etype}");
            assert_eq!(keys.kc, hex(kc), "{etype}");
            assert_eq!(key.checksum(2, &plain), hex(checksum), "{etype}");
        }
        // The sample encryption of an empty text.
        let key = Key::new(AES128_SHA256, &hex("3705d96080c17728a0e800eab6e0d23c")).expect("a key");
        let out = key.seal(2, &hex("7e5895eaf2672435bad817f545a37148"), b"");
        assert_eq!(
            out,
            hex("ef85fb890bb8472f4dab20394dca781dad877eda39d50c870c0d5a0a8e48c718")
        );
        assert_eq!(key.decrypt(2, &out), Some(Vec::new()));
    }

    #[test]
    fn round_trips_and_tampering() {
        for etype in SUPPORTED {
            let key = Key::fresh(etype).expect("a key");
            for length in [0, 1, 15, 16, 17, 100, 4096] {
                let plain: Vec<u8> = (0..length).map(|i| i as u8).collect();
                let mut cipher = key.encrypt(7, &plain);
                assert_eq!(cipher.len(), length + key.overhead());
                assert_eq!(key.decrypt(7, &cipher), Some(plain), "{etype} {length}");
                assert_eq!(key.decrypt(8, &cipher), None, "another usage");
                cipher[length / 2] ^= 1;
                assert_eq!(key.decrypt(7, &cipher), None, "changed");
            }
        }
    }
}
