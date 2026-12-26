//! What a container wrote since the last save of its layer, when its loader is killed by force. The
//! files are in shared memory: the process that started the loader, which outlives it, takes what
//! keeps them and writes the layer itself.
//!
//! The loader says where they are through a pipe, once before the saved layer comes back (the names
//! there are then are what the image brought) and once after it (the layer can be written from
//! here on). Nothing is done for a `--rm` container, and a loader with nobody above it has only the
//! autosave.

use crate::ram::foreign::{Foreign, Open};
use crate::section::{self, Section};
use crate::{files, image, layer, ram};
use std::collections::BTreeSet;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;
use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Memory::PAGE_READONLY;
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenEventW, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess,
};

/// The ends of the pipes the loader has: the one it writes to and the one it reads from.
const VAR: &str = "ELFO_SALVAGE";
const ARMED: u8 = b'A';

/// The loader's ends, taken from the environment as it starts.
static MINE: Mutex<Option<(PipeWriter, PipeReader)>> = Mutex::new(None);

fn mark_of(id: u32) -> Vec<u16> {
    format!("Local\\elfo-watched-{id}\0")
        .encode_utf16()
        .collect()
}

/// Whether a process above the loader of run `id` may still be writing its layer.
pub fn watched(id: u32) -> bool {
    // SAFETY: a NUL-terminated name; the handle is closed by the drop.
    unsafe {
        let h = OpenEventW(SYNCHRONIZE, 0, mark_of(id).as_ptr());
        !h.is_null() && {
            drop(OwnedHandle::from_raw_handle(h as _));
            true
        }
    }
}

/// Takes the ends the process above left, so that nothing this one starts has them. To be called
/// while there is a single thread.
pub fn take_env() {
    let Ok(text) = std::env::var(VAR) else {
        return;
    };
    // SAFETY: a single thread, the caller's promise.
    unsafe { std::env::remove_var(VAR) };
    let mut ends = text.split(',').filter_map(|h| h.parse::<usize>().ok());
    let (Some(w), Some(r)) = (ends.next(), ends.next()) else {
        return;
    };
    // SAFETY: handles inherited from the process above, owned from here on.
    let (w, r) = unsafe {
        SetHandleInformation(w as HANDLE, HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(r as HANDLE, HANDLE_FLAG_INHERIT, 0);
        (
            PipeWriter::from(OwnedHandle::from_raw_handle(w as _)),
            PipeReader::from(OwnedHandle::from_raw_handle(r as _)),
        )
    };
    *MINE.lock().expect("salvage mutex poisoned") = Some((w, r));
}

/// In the loader, with the files of the image there and the saved layer not yet: tells where they
/// are and waits until the process above has them.
pub fn tell(id: u32) {
    let mut mine = MINE.lock().expect("salvage mutex poisoned");
    let Some((to, from)) = mine.as_mut() else {
        return;
    };
    // The process that keeps the sections: one that dies with this one keeps nothing.
    let keeper = layer::kept(id).then(ram::holder::pid);
    let since = files::baseline_since();
    let (Some(keeper), Some(since)) = (keeper.filter(|&k| k != std::process::id()), since) else {
        *mine = None;
        return;
    };
    let (common, base) = ram::common::own_section();
    let mut fields = vec![
        format!("{keeper} {common} {base} {}", files::names_at()),
        format!("{} {}", since.0, since.1),
    ];
    for (at, len, handle) in section::images() {
        fields.push(format!("i{at} {len} {handle}"));
    }
    fields.extend(layer::tmpfs().into_iter().map(|p| format!("t{p}")));
    let text = fields.join("\0");
    let mut ack = [0];
    let told = to
        .write_all(&(text.len() as u32).to_le_bytes())
        .and_then(|()| to.write_all(text.as_bytes()))
        .and_then(|()| from.read_exact(&mut ack));
    if told.is_err() {
        *mine = None;
    }
}

/// In the loader, with the saved layer back.
pub fn arm() {
    if let Some((mut to, _)) = MINE.lock().expect("salvage mutex poisoned").take() {
        let _ = to.write_all(&[ARMED]);
    }
}

/// What the process above has of a container.
struct Held {
    /// Keeps the sections: it goes with the last handle to it.
    keeper: (u32, OwnedHandle),
    view: u64,
    base: u64,
    root: u64,
    images: Vec<(u64, u64, u64)>,
    since: (i64, i64),
    tmpfs: Vec<String>,
    /// The names the image brought.
    brought: BTreeSet<String>,
    /// There while the layer may still be written (see `watched`).
    mark: Option<OwnedHandle>,
}

/// The side of the process above.
pub struct Watch {
    /// The loader's ends, until it has started.
    theirs: Option<(PipeWriter, PipeReader)>,
    heard: Option<(PipeReader, PipeWriter)>,
    held: Option<mpsc::Receiver<Held>>,
}

impl Watch {
    /// Before the loader of run `id`, when it is known, is started. `None`: it is not watched.
    pub fn new(id: Option<u32>) -> Option<Watch> {
        let name = id.and_then(|id| crate::status::get(id, "name"));
        if name.is_some_and(|n| layer::goes_away(&n)) {
            return None;
        }
        let (heard, to) = io::pipe().ok()?;
        let (from, answer) = io::pipe().ok()?;
        Some(Watch {
            theirs: Some((to, from)),
            heard: Some((heard, answer)),
            held: None,
        })
    }

    /// The handles the loader is to inherit.
    pub fn handles(&self) -> Vec<HANDLE> {
        self.theirs
            .iter()
            .flat_map(|(w, r)| [w.as_raw_handle() as HANDLE, r.as_raw_handle() as HANDLE])
            .collect()
    }

    /// The variable of the loader, which makes the handles inheritable.
    pub fn env(&self) -> (String, String) {
        for h in self.handles() {
            // SAFETY: a handle of this process.
            unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
        }
        let ends: Vec<String> = self
            .handles()
            .iter()
            .map(|&h| (h as usize).to_string())
            .collect();
        (VAR.to_string(), ends.join(","))
    }

    /// The loader has started: `process` is it, open while this is, of the run `id`.
    pub fn serve(&mut self, process: HANDLE, id: u32) {
        let name = mark_of(id);
        // SAFETY: a NUL-terminated name; the handle is owned by the drop.
        let mark = unsafe {
            let h = CreateEventW(std::ptr::null(), 1, 0, name.as_ptr());
            (!h.is_null()).then(|| OwnedHandle::from_raw_handle(h as _))
        };
        self.theirs = None;
        let Some((mut heard, mut answer)) = self.heard.take() else {
            return;
        };
        let (done, held) = mpsc::channel();
        let process = process as usize;
        std::thread::spawn(move || {
            let Some(mut held) = hear(&mut heard, process as HANDLE) else {
                return;
            };
            let mut armed = [0];
            if answer.write_all(&[1]).is_ok()
                && heard.read_exact(&mut armed).is_ok()
                && armed[0] == ARMED
            {
                // Else the mark goes now: nothing is going to be written from here.
                held.mark = mark;
                let _ = done.send(held);
            }
        });
        self.held = Some(held);
    }

    /// The loader of container `id` has ended. If it did not save its layer as it went, writes it.
    /// `job`: what else runs in it ends first, as it would on Linux.
    pub fn ended(self, id: u32, job: Option<HANDLE>) {
        let Some(held) = self
            .held
            .and_then(|h| h.recv_timeout(Duration::from_secs(1)).ok())
        else {
            return;
        };
        if !layer::wants_salvage(id) {
            return;
        }
        for pid in job.map(crate::oom::members).unwrap_or_default() {
            if pid != held.keeper.0 {
                terminate(pid);
            }
        }
        held.write(id);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        section::unmap(self.view);
        for &(_, _, here) in &self.images {
            section::unmap(here);
        }
    }
}

fn terminate(pid: u32) {
    // SAFETY: the handle is closed by the drop.
    unsafe {
        let p = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !p.is_null() {
            let p = OwnedHandle::from_raw_handle(p as _);
            TerminateProcess(p.as_raw_handle() as HANDLE, 137);
        }
    }
}

/// Reads what the loader tells and takes hold of it.
fn hear(from: &mut PipeReader, loader: HANDLE) -> Option<Held> {
    let mut len = [0; 4];
    from.read_exact(&mut len).ok()?;
    let mut text = vec![0; u32::from_le_bytes(len) as usize];
    from.read_exact(&mut text).ok()?;
    let text = String::from_utf8(text).ok()?;
    let mut fields = text.split('\0');
    let numbers = |s: &str| -> Vec<u64> { s.split(' ').filter_map(|n| n.parse().ok()).collect() };
    let [keeper, common, base, root] = numbers(fields.next()?)[..] else {
        return None;
    };
    let (seg, nano) = fields.next()?.split_once(' ')?;
    let since = (seg.parse().ok()?, nano.parse().ok()?);
    // SAFETY: the handle is owned by the drop.
    let process = unsafe {
        let p = OpenProcess(PROCESS_DUP_HANDLE | PROCESS_SYNCHRONIZE, 0, keeper as u32);
        (!p.is_null()).then(|| OwnedHandle::from_raw_handle(p as _))?
    };
    let view = |handle: u64, len: u64| -> Option<u64> {
        let sec = Section::of(loader, handle)?;
        Some(section::map(&sec, 0, len, PAGE_READONLY, None).ok()?.base)
    };
    let mut held = Held {
        keeper: (keeper as u32, process),
        view: view(common, ram::common::HEAP_BYTES)?,
        base,
        root,
        images: Vec::new(),
        since,
        tmpfs: Vec::new(),
        brought: BTreeSet::new(),
        mark: None,
    };
    for f in fields {
        if let Some(image) = f.strip_prefix('i') {
            let [at, len, handle] = numbers(image)[..] else {
                return None;
            };
            held.images.push((at, len, view(handle, len)?));
        } else if let Some(path) = f.strip_prefix('t') {
            held.tmpfs.push(path.to_string());
        }
    }
    let entries = held.files(&|_| None).entries(held.root)?;
    held.brought = entries
        .into_iter()
        .map(|e| e.path)
        .filter(|p| files::shown(p))
        .collect();
    Some(held)
}

impl Held {
    fn files<'a>(&self, open: &'a Open<'a>) -> Foreign<'a> {
        Foreign {
            view: self.view,
            base: self.base,
            images: self.images.clone(),
            open,
        }
    }

    /// Writes the layer of `id` as the loader would have. Nothing changes unless all of it can be
    /// read: what was saved last is better than a part of what there was.
    fn write(&self, id: u32) {
        let open = |copies: &[(u32, u32)]| -> Option<Section> {
            let (_, h) = copies.iter().find(|c| c.0 == self.keeper.0)?;
            Section::of(self.keeper.1.as_raw_handle() as HANDLE, u64::from(*h))
        };
        let foreign = self.files(&open);
        let Some(entries) = foreign.entries(self.root) else {
            return;
        };
        let now = entries
            .iter()
            .filter(|e| files::shown(&e.path))
            .map(|e| (e.path.clone(), e.mtime.max(e.ctime)));
        let mut list = files::diff(&self.brought, self.since, now);
        list.retain(|(_, p)| !layer::generated(p) && !layer::under(&self.tmpfs, p));
        let by_path: std::collections::HashMap<&str, _> =
            entries.iter().map(|e| (e.path.as_str(), e)).collect();
        layer::write_from(id, &list, |path, tar| {
            let e = by_path.get(path).ok_or(io::ErrorKind::NotFound)?;
            let (size, mut content) = foreign
                .content(e)
                .ok_or_else(|| io::Error::other("a file of the container cannot be read"))?;
            let mut node = image::Node {
                path: path.to_string(),
                mode: e.mode,
                uid: e.uid,
                gid: e.gid,
                data: Vec::new().into(),
            };
            if e.mode & files::S_IFMT == files::S_IFLNK {
                let mut target = Vec::new();
                content.read_to_end(&mut target)?;
                node.data = target.into();
                return tar.write(&image::item_of(&node), 0, io::empty());
            }
            tar.write(&image::item_of(&node), size, content)
        });
    }
}
