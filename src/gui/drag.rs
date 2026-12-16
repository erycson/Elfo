//! What was dropped on a window of Windows, taken into the container: the files are written
//! under `/tmp`, and programs get their addresses.

use super::server::request;
use super::*;
use crate::files::{self, ops};

/// The most files and folders one drag takes out.
const MOST: usize = 20_000;
/// Where the files of the drops go.
const ROOT_DIR: &str = "/tmp/.elfo-drop";
const AT_FDCWD: u64 = -100i64 as u64;
const O_WRONLY: u64 = 1;
const O_CREAT: u64 = 0o100;
const O_TRUNC: u64 = 0o1000;

/// What a program gets from a drop.
#[derive(Default)]
pub struct Dropped {
    /// The files and folders at the top, one `file://` address on each line.
    pub uris: Vec<u8>,
    pub text: Vec<u8>,
}

impl Dropped {
    /// The data of a type, if the drop has it.
    pub fn get(&self, kind: &str) -> Option<&[u8]> {
        let data = match kind {
            URI_TYPE => &self.uris,
            "text/plain;charset=utf-8" | "text/plain" | "UTF8_STRING" | "TEXT" | "STRING" => {
                &self.text
            }
            _ => return None,
        };
        (!data.is_empty()).then_some(data.as_slice())
    }

    /// The types it can be asked in.
    pub fn types(&self) -> Vec<&'static str> {
        if !self.uris.is_empty() {
            vec![URI_TYPE]
        } else if !self.text.is_empty() {
            vec!["UTF8_STRING", "text/plain;charset=utf-8", "text/plain"]
        } else {
            Vec::new()
        }
    }
}

pub const URI_TYPE: &str = "text/uri-list";

/// A path as an address: the bytes an address cannot hold are written in hexadecimal.
fn uri(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b.into());
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Takes the drop `number` from the window server, writing its files.
pub fn take(number: u32) -> Dropped {
    let mut dropped = Dropped::default();
    let folder = format!("{ROOT_DIR}/{number}");
    for dir in ["/tmp", ROOT_DIR, &folder] {
        // Fails when it is there.
        let _ = ops::mkdir(AT_FDCWD, dir, 0o755);
    }
    for index in 0u32.. {
        let mut chunk = 0u32;
        let mut file = None;
        let more = loop {
            let Some(reply) = request(DROP_GET, &[number, index, chunk], &[]) else {
                break false;
            };
            let word = |k: usize| {
                reply
                    .get(k * 4..k * 4 + 4)
                    .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            };
            let (kind, more, length) = (word(0), word(1) != 0, word(2) as usize);
            if kind == 0 {
                break false;
            }
            let Some((name, data)) = reply.get(12..).and_then(|d| d.split_at_checked(length))
            else {
                break false;
            };
            let name = String::from_utf8_lossy(name);
            // A name that would leave the folder is not one Windows gives.
            if name.split('/').any(|part| part == "..") {
                break true;
            }
            let path = format!("{folder}/{name}");
            let top = !name.is_empty() && !name.contains('/');
            if kind == DROP_TEXT {
                dropped.text = data.to_vec();
                break true;
            }
            if chunk == 0 && top {
                dropped
                    .uris
                    .extend_from_slice(format!("{}\r\n", uri(&path)).as_bytes());
            }
            if kind == DROP_DIR {
                let _ = ops::mkdir(AT_FDCWD, &path, 0o755);
                break true;
            }
            if chunk == 0 {
                let flags = O_WRONLY | O_CREAT | O_TRUNC;
                file = u64::try_from(files::open_at(AT_FDCWD, &path, flags, 0o644)).ok();
            }
            if let Some(fd) = file {
                let mut at = 0;
                while at < data.len() {
                    let n = files::write(fd, &data[at..]);
                    if n <= 0 {
                        break;
                    }
                    at += n as usize;
                }
            }
            if !more {
                break true;
            }
            chunk += 1;
        };
        if let Some(fd) = file {
            files::close(fd);
        }
        if !more {
            break;
        }
    }
    dropped
}

/// A path from an address.
fn path_of(uri: &str) -> Option<String> {
    let rest = uri.trim().strip_prefix("file://")?;
    // The host of the address, usually none.
    let path = &rest[rest.find('/')?..];
    let mut bytes = Vec::with_capacity(path.len());
    let mut at = path.bytes();
    while let Some(b) = at.next() {
        if b == b'%' {
            let digit = |b: Option<u8>| char::from(b?).to_digit(16);
            let (high, low) = (digit(at.next())?, digit(at.next())?);
            bytes.push((high * 16 + low) as u8);
        } else {
            bytes.push(b);
        }
    }
    String::from_utf8(bytes).ok()
}

/// What a program drags out of the windows goes to Windows: the files of a list of addresses,
/// else the text.
pub fn export(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let mut left = MOST;
    let mut any = false;
    for line in text.lines().filter(|l| l.starts_with("file://")) {
        if let Some(path) = path_of(line) {
            let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
            if !name.is_empty() {
                any |= stage(&path, name, &mut left);
            }
        }
    }
    if !any {
        if text.starts_with("file://") || data.is_empty() || data.len() > DROP_CHUNK {
            return;
        }
        send(DROP_TEXT, true, "", data);
    }
    request(DRAG_OUT, &[], &[]);
}

fn send(kind: u32, first: bool, name: &str, data: &[u8]) -> bool {
    let tail = [name.as_bytes(), data].concat();
    request(
        DRAG_FILE,
        &[kind, u32::from(first), name.len() as u32],
        &tail,
    )
    .is_some()
}

/// Sends a file or a folder of the container, by its name in the drag. Links are followed only
/// at the top. Whether it went.
fn stage(path: &str, name: &str, left: &mut usize) -> bool {
    if *left == 0 {
        return false;
    }
    *left -= 1;
    let Ok(fd) = u64::try_from(files::open_at(AT_FDCWD, path, 0, 0)) else {
        return false;
    };
    let mut records = vec![0u8; 1 << 16];
    let mut n = files::getdents64(fd, &mut records);
    let sent = if n >= 0 {
        let sent = send(DROP_DIR, true, name, &[]);
        while n > 0 {
            let mut at = 0;
            while at < n as usize {
                let size = usize::from(u16::from_le_bytes([records[at + 16], records[at + 17]]));
                let kind = records[at + 18];
                let child: Vec<u8> = records[at + 19..at + size]
                    .iter()
                    .copied()
                    .take_while(|&b| b != 0)
                    .collect();
                at += size;
                let child = String::from_utf8_lossy(&child);
                // Folders and files: not links, which may lead anywhere or around.
                if child != "." && child != ".." && matches!(kind, 4 | 8) {
                    let (path, name) = (format!("{path}/{child}"), format!("{name}/{child}"));
                    stage(&path, &name, left);
                }
            }
            n = files::getdents64(fd, &mut records);
        }
        sent
    } else {
        let mut chunk = vec![0u8; 1 << 20];
        let mut first = true;
        loop {
            let n = files::read(fd, &mut chunk);
            if n < 0 || (n == 0 && !first) {
                break n == 0;
            }
            if !send(DROP_FILE, first, name, &chunk[..n as usize]) {
                break false;
            }
            first = false;
            if n == 0 {
                break true;
            }
        }
    };
    files::close(fd);
    sent
}

#[cfg(test)]
mod tests {
    #[test]
    fn paths_of_addresses() {
        let path = super::path_of("file:///tmp/a%20b\r").unwrap();
        assert_eq!(path, "/tmp/a b");
        assert!(super::path_of("http://x/y").is_none());
    }

    #[test]
    fn addresses_of_files() {
        assert_eq!(
            super::uri("/tmp/a b/ção#1"),
            "file:///tmp/a%20b/%C3%A7%C3%A3o%231"
        );
    }
}
