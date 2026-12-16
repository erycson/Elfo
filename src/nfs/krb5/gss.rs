//! The Kerberos mechanism of GSS-API (RFC 4121), from the side that starts: the token that
//! opens a context, the server's answer, and the tokens that sign or seal a message.

use super::crypto::{self, Key};
use super::der::{self, Value};
use super::kdc::{self, Ticket};

/// `1.2.840.113554.1.2.2`.
const MECHANISM: &[u8] = &[0x06, 9, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x12, 1, 2, 2];

const ACCEPTOR_SEAL: u32 = 22;
const ACCEPTOR_SIGN: u32 = 23;
const INITIATOR_SEAL: u32 = 24;
const INITIATOR_SIGN: u32 = 25;

const SENT_BY_ACCEPTOR: u8 = 1;
const SEALED: u8 = 2;
const ACCEPTOR_SUBKEY: u8 = 4;

/// Mutual authentication, confidentiality and integrity, as the checksum of the authenticator
/// lists them.
const ASKED: u32 = 2 | 16 | 32;

/// A context being opened or open.
pub struct Context {
    /// The session key of the ticket, which the server's answer opens with.
    session: Key,
    /// The key of the messages: the server's subkey, else the one sent to it.
    key: Key,
    acceptor_subkey: bool,
    sent: u64,
}

fn framed(body: &[u8]) -> Vec<u8> {
    der::tlv(der::application(0), &[MECHANISM, body].concat())
}

/// What follows the mechanism in a token: its two bytes of kind and the message.
fn unframed(token: &[u8]) -> Option<&[u8]> {
    let outer = Value::parse(token, der::application(0))?;
    outer.content.strip_prefix(MECHANISM)
}

/// Starts a context with the holder of `ticket`: the context and the token to send.
pub fn start(ticket: &Ticket) -> (Context, Vec<u8>) {
    // The length of the channel bindings, the bindings (none) and the flags, little-endian.
    let mut checksum = 16u32.to_le_bytes().to_vec();
    checksum.extend_from_slice(&[0; 16]);
    checksum.extend_from_slice(&ASKED.to_le_bytes());
    let subkey = Key::fresh(ticket.key.etype).expect("the enctype of a key");
    let number = u32::from_be_bytes(crypto::random()) >> 2;
    let request = kdc::ap_request(
        ticket,
        11,
        // Mutual authentication is required.
        0x2000_0000,
        (0x8003, &checksum),
        Some(&subkey),
        Some(number),
    );
    let token = framed(&[&[1, 0], &request[..]].concat());
    let context = Context {
        session: ticket.key.clone(),
        key: subkey,
        acceptor_subkey: false,
        sent: u64::from(number),
    };
    (context, token)
}

impl Context {
    /// Takes the server's `AP-REP`, which proves it holds the service's key.
    pub fn accept(&mut self, token: &[u8]) -> Result<(), &'static str> {
        let body = unframed(token).ok_or("not a Kerberos token")?;
        let (kind, message) = body.split_at_checked(2).ok_or("a token cut short")?;
        if kind != [2, 0] {
            return Err("the server did not accept the ticket");
        }
        let read = || -> Option<Option<Key>> {
            let reply = Value::parse(message, der::application(15))?;
            let reply = Value::parse(reply.content, der::SEQUENCE)?;
            let plain = kdc::decrypted(reply.get(2)?, &self.session, 12)?;
            let part = Value::parse(&plain, der::application(27))?;
            let part = Value::parse(part.content, der::SEQUENCE)?;
            match part.get(2) {
                Some(subkey) => kdc::read_key(subkey).map(Some),
                None => Some(None),
            }
        };
        if let Some(subkey) = read().ok_or("the server's answer does not open")? {
            self.key = subkey;
            self.acceptor_subkey = true;
        }
        Ok(())
    }

    fn header(&mut self, id: [u8; 2], mut flags: u8) -> [u8; 16] {
        if self.acceptor_subkey {
            flags |= ACCEPTOR_SUBKEY;
        }
        let mut header = [0xFF; 16];
        header[..2].copy_from_slice(&id);
        header[2] = flags;
        header[8..].copy_from_slice(&self.sent.to_be_bytes());
        self.sent += 1;
        header
    }

    /// A `MIC` token over `data`.
    pub fn sign(&mut self, data: &[u8]) -> Vec<u8> {
        let header = self.header([4, 4], 0);
        let checksum = self.key.checksum(INITIATOR_SIGN, &[data, &header].concat());
        [&header[..], &checksum].concat()
    }

    /// Whether `token` is the server's `MIC` of `data`.
    pub fn verify(&self, data: &[u8], token: &[u8]) -> bool {
        let Some((header, checksum)) = token.split_at_checked(16) else {
            return false;
        };
        header[..2] == [4, 4]
            && header[2] & SENT_BY_ACCEPTOR != 0
            && self
                .key
                .verify(ACCEPTOR_SIGN, &[data, header].concat(), checksum)
    }

    /// A `Wrap` token that hides `data`.
    pub fn seal(&mut self, data: &[u8]) -> Vec<u8> {
        let mut header = self.header([5, 4], SEALED);
        // No filler and no rotation.
        header[4..8].copy_from_slice(&[0; 4]);
        let sealed = self.key.encrypt(INITIATOR_SEAL, &[data, &header].concat());
        [&header[..], &sealed].concat()
    }

    /// The data of a `Wrap` token of the server.
    pub fn open(&self, token: &[u8]) -> Option<Vec<u8>> {
        let (header, sealed) = token.split_at_checked(16)?;
        if header[..2] != [5, 4]
            || header[2] & (SENT_BY_ACCEPTOR | SEALED) != SENT_BY_ACCEPTOR | SEALED
        {
            return None;
        }
        let filler = usize::from(u16::from_be_bytes([header[4], header[5]]));
        let rotation = usize::from(u16::from_be_bytes([header[6], header[7]]));
        let mut sealed = sealed.to_vec();
        if !sealed.is_empty() {
            let by = rotation % sealed.len();
            sealed.rotate_left(by);
        }
        let mut plain = self.key.decrypt(ACCEPTOR_SEAL, &sealed)?;
        let n = plain.len().checked_sub(16)?;
        // The header sealed inside is the one outside, before the rotation was set.
        let inside = &plain[n..];
        if inside[..6] != header[..6] || inside[8..] != header[8..] {
            return None;
        }
        plain.truncate(n.checked_sub(filler)?);
        Some(plain)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The server's side of the tokens, which only the tests play.
    fn acceptor(context: &Context, header: [u8; 16], data: &[u8], rotation: u16) -> Vec<u8> {
        if header[..2] == [4, 4] {
            let checksum = context
                .key
                .checksum(ACCEPTOR_SIGN, &[data, &header].concat());
            return [&header[..], &checksum].concat();
        }
        let mut sealed = context
            .key
            .encrypt(ACCEPTOR_SEAL, &[data, &header].concat());
        let by = usize::from(rotation) % sealed.len();
        sealed.rotate_right(by);
        let mut outer = header;
        outer[6..8].copy_from_slice(&rotation.to_be_bytes());
        [&outer[..], &sealed].concat()
    }

    /// RFC 4121 publishes no sample tokens: the layout is checked against the server's side as
    /// the RFC writes it.
    #[test]
    fn tokens_of_both_sides() {
        let key = Key::fresh(crypto::AES256_SHA1).expect("a key");
        let mut context = Context {
            session: key.clone(),
            key,
            acceptor_subkey: true,
            sent: 7,
        };
        let mic = context.sign(b"header");
        assert_eq!(
            &mic[..16],
            [4, 4, 4, 255, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 7]
        );
        assert_eq!(mic.len(), 16 + 12);
        assert!(!context.verify(b"header", &mic), "its own direction");

        let mut header = [255; 16];
        header[..2].copy_from_slice(&[4, 4]);
        header[2] = SENT_BY_ACCEPTOR | ACCEPTOR_SUBKEY;
        let theirs = acceptor(&context, header, b"reply", 0);
        assert!(context.verify(b"reply", &theirs));
        assert!(!context.verify(b"replz", &theirs));

        header[..2].copy_from_slice(&[5, 4]);
        header[2] = SENT_BY_ACCEPTOR | SEALED | ACCEPTOR_SUBKEY;
        header[4..8].copy_from_slice(&[0; 4]);
        for rotation in [0, 28, 500] {
            let token = acceptor(&context, header, b"a longer message than a block", rotation);
            assert_eq!(
                context.open(&token).as_deref(),
                Some(&b"a longer message than a block"[..]),
                "{rotation}"
            );
        }
        let sealed = context.seal(b"data");
        assert_eq!(&sealed[..4], [5, 4, 6, 255]);
        assert_eq!(sealed.len(), 16 + 4 + 16 + context.key.overhead());
        assert!(context.open(&sealed).is_none(), "its own direction");
    }

    #[test]
    fn the_token_that_starts() {
        let token = framed(b"\x01\x00rest");
        assert_eq!(unframed(&token), Some(&b"\x01\x00rest"[..]));
        assert_eq!(token[0], 0x60);
    }
}
