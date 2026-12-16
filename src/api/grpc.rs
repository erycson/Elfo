//! gRPC over `h2`: messages with their 5-byte head, and the status in the trailers.

use super::h2::{Exchange, H2};
use super::hpack::Headers;
use std::io::{self, Read};
use std::sync::Arc;

pub const UNKNOWN: u32 = 2;
pub const UNIMPLEMENTED: u32 = 12;

/// A call, from either side.
pub struct Call {
    pub exchange: Exchange,
    /// The request's metadata (the answering side).
    pub headers: Headers,
    started: bool,
}

pub fn value<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// `grpc-message` is percent-encoded.
fn encode_message(m: &str) -> String {
    let mut out = String::new();
    for b in m.bytes() {
        if (0x20..0x7f).contains(&b) && b != b'%' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode_message(m: &str) -> String {
    let b = m.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let hex = |i: usize| b.get(i).and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Call {
    /// The answering side of a request that arrived.
    pub fn answer(exchange: Exchange, headers: Headers) -> Call {
        Call {
            exchange,
            headers,
            started: false,
        }
    }

    /// Calls `path` (`/package.Service/Method`) with this metadata.
    pub fn start(h2: &Arc<H2>, path: &str, metadata: &[(&str, &str)]) -> io::Result<Call> {
        let mut headers = vec![
            (":method", "POST"),
            (":scheme", "http"),
            (":path", path),
            (":authority", "localhost"),
            ("content-type", "application/grpc"),
            ("user-agent", "grpc-go/1.72.0"),
            ("te", "trailers"),
        ];
        headers.extend_from_slice(metadata);
        Ok(Call {
            exchange: h2.open(&headers)?,
            headers: Headers::new(),
            started: true,
        })
    }

    /// A second hand on the call: one thread reads while another writes.
    pub fn another(&self) -> Call {
        Call {
            exchange: self.exchange.another(),
            headers: self.headers.clone(),
            started: self.started,
        }
    }

    pub fn path(&self) -> &str {
        value(&self.headers, ":path").unwrap_or("")
    }

    /// The next message; `None` when the peer has sent them all.
    pub fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut head = [0u8; 5];
        let mut got = 0;
        while got < 5 {
            let n = self.exchange.read(&mut head[got..])?;
            if n == 0 {
                return if got == 0 {
                    Ok(None)
                } else {
                    Err(io::ErrorKind::UnexpectedEof.into())
                };
            }
            got += n;
        }
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if head[0] != 0 || len > 64 << 20 {
            return Err(io::Error::other("unsupported gRPC message"));
        }
        let mut message = vec![0; len];
        self.exchange.read_exact(&mut message)?;
        Ok(Some(message))
    }

    fn respond_head(&mut self) -> io::Result<()> {
        if !self.started {
            self.started = true;
            self.exchange.send_headers(
                &[(":status", "200"), ("content-type", "application/grpc")],
                false,
            )?;
        }
        Ok(())
    }

    pub fn send(&mut self, message: &[u8]) -> io::Result<()> {
        self.respond_head()?;
        let mut out = Vec::with_capacity(message.len() + 5);
        out.push(0);
        out.extend_from_slice(&(message.len() as u32).to_be_bytes());
        out.extend_from_slice(message);
        self.exchange.send(&out, false)
    }

    /// No more requests (the calling side).
    pub fn close_send(&mut self) -> io::Result<()> {
        self.exchange.send(&[], true)
    }

    /// The answer's status (the calling side), after its messages.
    pub fn status(&mut self) -> Result<(), String> {
        let trailers = self.exchange.trailers();
        match value(&trailers, "grpc-status") {
            Some("0") => Ok(()),
            _ => Err(value(&trailers, "grpc-message")
                .map_or_else(|| "the call was not answered".into(), decode_message)),
        }
    }

    /// Ends the answer.
    pub fn end(self, code: u32, message: &str) -> io::Result<()> {
        self.end_with(code, message, None)
    }

    /// Ends the answer with the details of an error (a `google.rpc.Status`).
    pub fn end_with(mut self, code: u32, message: &str, details: Option<&[u8]>) -> io::Result<()> {
        self.respond_head()?;
        let code = code.to_string();
        let message = encode_message(message);
        let mut trailers = vec![("grpc-status", code.as_str())];
        if !message.is_empty() {
            trailers.push(("grpc-message", message.as_str()));
        }
        let details = details.map(crate::registry::base64);
        if let Some(details) = &details {
            trailers.push(("grpc-status-details-bin", details.as_str()));
        }
        self.exchange.send_headers(&trailers, true)
    }
}
