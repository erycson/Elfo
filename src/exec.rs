//! execve inside the same Windows process: the pid, the descriptors and the directory stay; the image,
//! the heap, the mappings and the stack are replaced.
//!
//! Everything that can fail is done beforehand, with the old program intact. The swap runs off the
//! guest stack (which is about to be discarded), on the loader's original stack.

use crate::elf::{self, Elf};
use crate::files::{self, S_IFMT, S_IFREG, ops, ops::AT_FDCWD};
use crate::sys::errno::{E2BIG, EACCES, EAGAIN, EFAULT, EINVAL, ELOOP, ENOENT, ENOEXEC};
use crate::{loader, mem, process, threads};
use std::sync::{Arc, Mutex};

const AT_EMPTY_PATH: u64 = 0x1000;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const MAX_ARGUMENTS: usize = 2 << 20;
const MAX_SHEBANGS: usize = 4;
const MAX_TEXT: usize = 128 << 10;
const LINE_SHEBANG: usize = 256;

/// Program read and checked, ready to replace the current one.
pub struct Program {
    /// Guest path, for /proc/self/exe.
    pub path: String,
    /// Process name (comm).
    pub name: String,
    pub data: Arc<Vec<u8>>,
    pub elf: Elf,
    /// PT_INTERP interpreter: (path, bytes, ELF).
    pub interp: Option<(String, Arc<Vec<u8>>, Elf)>,
    pub argv: Vec<String>,
    pub envp: Vec<String>,
    /// The executable is mapped from its file, not copied: `data` only holds its first bytes.
    pub mapped: bool,
}

/// What is read of an executable that is going to be mapped: the headers are in it.
const HEAD: usize = 64 << 10;

/// A large executable of the image, parsed from its first bytes: copying it whole would cost more
/// than the rest of the execve, and the pages it does not run would be read for nothing.
fn large(dirfd: u64, path: &str, follow: bool) -> Option<(Arc<Vec<u8>>, Elf)> {
    let st = ops::stat_at(dirfd, path, follow).ok()?;
    if st.size <= LARGEST_KEPT as u64
        || st.mode & S_IFMT != S_IFREG
        || st.mode & 0o111 == 0
        || !crate::cred::allow(&st, crate::cred::X)
    {
        return None;
    }
    let head = files::mappable_head(dirfd, path, HEAD)?;
    let elf = elf::parse_head(&head, st.size).ok()?;
    Some((Arc::new(head), elf))
}

static PENDING: Mutex<Option<Box<Program>>> = Mutex::new(None);
/// Reads the ELF at `path` (a guest path) and its interpreter.
fn interpreter(guest: &str) -> Result<(String, Arc<Vec<u8>>, Elf), i64> {
    let data = read_program(AT_FDCWD, guest, true)?;
    let elf = elf::parse(&data).map_err(|_| -ENOEXEC)?;
    if !elf.is_dyn() {
        return Err(-ENOEXEC);
    }
    // /proc/self/maps names the file, not a link to it.
    let path = ops::absolute_with_links(AT_FDCWD, guest, true)?;
    Ok((path, data, elf))
}

/// The last executables read, by file identity. A `fork` child inherits them, so the usual
/// `fork` + `exec` of the same program (a shell running a busybox applet) reads nothing again.
static READ: Mutex<Vec<(Identity, Arc<Vec<u8>>)>> = Mutex::new(Vec::new());
const READ_KEPT: usize = 4;
/// Largest executable kept in memory after it is loaded: shells and tools run over and over are
/// small, while a server's binary would sit there for the whole life of the container.
pub const LARGEST_KEPT: usize = 4 << 20;

/// Device, inode, size, modification and change times: a rewritten file does not match.
type Identity = (u64, u64, u64, i64, i64, i64, i64);

/// Bytes of a guest executable file (disk, temp FS or /proc).
fn read_program(dirfd: u64, path: &str, follow: bool) -> Result<Arc<Vec<u8>>, i64> {
    let st = ops::stat_at(dirfd, path, follow)?;
    if st.mode & S_IFMT != S_IFREG
        || st.mode & 0o111 == 0
        || !crate::cred::allow(&st, crate::cred::X)
    {
        return Err(-EACCES);
    }
    let identity = (
        st.dev,
        st.ino,
        st.size,
        st.mtime.seg,
        st.mtime.nano,
        st.ctime.seg,
        st.ctime.nano,
    );
    // Without an inode or a size (/proc) there is nothing to tell one content from another.
    let known = st.ino != 0 && st.size != 0;
    if known {
        let read = READ.lock().expect("exec cache");
        if let Some((_, data)) = read.iter().find(|(i, _)| *i == identity) {
            return Ok(data.clone());
        }
    }
    let data = Arc::new(files::read_everything(dirfd, path)?);
    if known && data.len() <= LARGEST_KEPT {
        let mut read = READ.lock().expect("exec cache");
        if read.len() == READ_KEPT {
            read.remove(0);
        }
        read.push((identity, data.clone()));
    }
    Ok(data)
}

/// Keeps the program the loader itself read at startup, like any other one read here.
pub fn remember(path: &str, data: &Arc<Vec<u8>>) {
    if data.len() <= LARGEST_KEPT
        && let Ok(st) = ops::stat_at(AT_FDCWD, path, true)
        && st.ino != 0
        && st.size == data.len() as u64
    {
        let identity = (
            st.dev,
            st.ino,
            st.size,
            st.mtime.seg,
            st.mtime.nano,
            st.ctime.seg,
            st.ctime.nano,
        );
        let mut read = READ.lock().expect("exec cache");
        if read.len() == READ_KEPT {
            read.remove(0);
        }
        read.push((identity, data.clone()));
    }
}

/// An interpreter for the program the loader itself starts.
pub fn startup_interpreter(guest: &str) -> Result<(String, Arc<Vec<u8>>, Elf), i64> {
    interpreter(guest)
}

/// `#!interpreter argument`: the rest of the line is a single argument, as on Linux.
fn shebang(data: &[u8]) -> Option<(String, Option<String>)> {
    let line = data.strip_prefix(b"#!")?;
    let line = &line[..line.len().min(LINE_SHEBANG)];
    let line = line.split(|&b| b == b'\n').next()?;
    let line = String::from_utf8_lossy(line);
    let line = line.trim_matches([' ', '\t', '\r']);
    let (interp, rest) = line.split_once([' ', '\t']).unwrap_or((line, ""));
    let rest = rest.trim_matches([' ', '\t']);
    Some((
        interp.to_string(),
        (!rest.is_empty()).then(|| rest.to_string()),
    ))
}

fn prepare(
    dirfd: u64,
    path: String,
    mut argv: Vec<String>,
    envp: Vec<String>,
    follow: bool,
) -> Result<Program, i64> {
    // Linux names the process after what was asked for, a script included.
    let name = path.rsplit('/').next().unwrap_or_default().to_string();
    let mut current = path;
    let mut dirfd = dirfd;
    for _ in 0..=MAX_SHEBANGS {
        let large = large(dirfd, &current, follow);
        let mapped = large.is_some();
        let (data, elf) = match large {
            Some((data, elf)) => (data, Some(elf)),
            None => (read_program(dirfd, &current, follow)?, None),
        };
        if let Some((interp, arg)) = shebang(&data) {
            if interp.is_empty() {
                return Err(-ENOEXEC);
            }
            let mut new = vec![interp.clone()];
            new.extend(arg);
            new.push(current.clone());
            new.extend(argv.into_iter().skip(1));
            argv = new;
            current = interp;
            dirfd = AT_FDCWD;
            continue;
        }
        let elf = match elf {
            Some(elf) => elf,
            None => elf::parse(&data).map_err(|_| -ENOEXEC)?,
        };
        let interp = match &elf.interp {
            Some(g) => Some(interpreter(g)?),
            None => None,
        };
        // /proc/self/exe points to the real executable, not to the link itself.
        let path = ops::absolute_with_links(dirfd, &current, true)?;
        return Ok(Program {
            path,
            name,
            data,
            elf,
            interp,
            argv,
            envp,
            mapped,
        });
    }
    Err(-ELOOP)
}

/// Guest program already checked, for a new process (HEALTHCHECK).
pub fn program(path: String, argv: Vec<String>, envp: Vec<String>) -> Result<Program, i64> {
    prepare(AT_FDCWD, path, argv, envp, true)
}

/// NULL-terminated vector of strings. A null pointer means an empty vector, as on Linux.
fn vector(mut p: u64, total: &mut usize) -> Result<Vec<String>, i64> {
    let mut v = Vec::new();
    if p == 0 {
        return Ok(v);
    }
    loop {
        // SAFETY: guest pointer vector, NULL-terminated.
        let s = unsafe { mem::read(p, 8) };
        if s == 0 {
            return Ok(v);
        }
        // SAFETY: guest C string.
        let s = unsafe { mem::cstr(s, MAX_TEXT) };
        *total += s.len() + 9;
        if *total > MAX_ARGUMENTS {
            return Err(-E2BIG);
        }
        v.push(s);
        p += 8;
    }
}

/// execve / execveat. On success returns 0 and leaves the swap pending.
pub fn execve(dirfd: u64, path: u64, argv: u64, envp: u64, flags: u64) -> i64 {
    if flags & !(AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW) != 0 {
        return -EINVAL;
    }
    if path == 0 {
        return -EFAULT;
    }
    // SAFETY: guest C string.
    let mut path = unsafe { mem::cstr(path, MAX_TEXT) };
    if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return -ENOENT;
        }
        path = format!("/proc/self/fd/{dirfd}");
    }
    if crate::tree::too_many_for_exec() {
        return -EAGAIN;
    }
    let mut total = 0;
    let r = vector(argv, &mut total).and_then(|mut a| {
        let mut e = vector(envp, &mut total)?;
        crate::gpu::inherited_environment(&mut e);
        if a.is_empty() {
            a.push(String::new());
        }
        prepare(dirfd, path, a, e, flags & AT_SYMLINK_NOFOLLOW == 0)
    });
    match r {
        Ok(p) => {
            // The old program's memory goes: what it wrote is accounted first.
            crate::charge::sync();
            crate::cred::renewed();
            *PENDING.lock().expect("exec mutex poisoned") = Some(Box::new(p));
            0
        }
        Err(e) => e,
    }
}

/// Performs the swap, already off the guest stack.
pub extern "win64" fn swap() -> ! {
    let p = {
        let _d = threads::enter();
        // The other threads of the old program cease to exist.
        threads::end_other();
        PENDING.lock().expect("exec mutex poisoned").take()
    };
    let Some(p) = p else {
        process::die_by_signal(11)
    };
    loader::replace(*p)
}

#[cfg(test)]
mod tests {
    use super::shebang;

    #[test]
    fn shebang_joins_the_rest_into_one_argument() {
        assert_eq!(shebang(b"\x7fELF"), None);
        assert_eq!(shebang(b"#!/bin/sh\necho"), Some(("/bin/sh".into(), None)));
        assert_eq!(
            shebang(b"#! /usr/bin/env  python3 -u \n"),
            Some(("/usr/bin/env".into(), Some("python3 -u".into())))
        );
    }
}
