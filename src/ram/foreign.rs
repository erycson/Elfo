//! The files of a container as they are in the memory of its processes, read by one that is not of
//! them: the process above a loader that was killed, which held the sections. The memory is mapped
//! wherever there is room, so every address in it is translated, and checked: the loader may have
//! been killed in the middle of a change. Nothing is locked or written.

use super::common::{self, Vector};
use super::space::Name;
use super::{Node, Seg};
use crate::files::{S_IFLNK, S_IFMT, S_IFREG};
use crate::section::{self, Section};
use std::io::{self, Read};
use windows_sys::Win32::System::Memory::PAGE_READONLY;

/// A handle to the section of a segment, from the pairs `(pid, handle)` of those that keep it.
pub type Open<'a> = dyn Fn(&[(u32, u32)]) -> Option<Section> + 'a;

/// What is needed to read the files: a view of the common memory, where it is in the container, and
/// the views of its image there and here.
pub struct Foreign<'a> {
    pub view: u64,
    pub base: u64,
    /// `(address in the container, bytes, address here)`.
    pub images: Vec<(u64, u64, u64)>,
    pub open: &'a Open<'a>,
}

/// A name and what it has.
pub struct Entry {
    pub path: String,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
    node: u64,
}

impl Foreign<'_> {
    /// Where the `len` bytes at the container's `addr` are here.
    fn at(&self, addr: u64, len: u64) -> Option<u64> {
        let off = addr.checked_sub(self.base)?;
        (off.checked_add(len)? <= common::committed(self.view)).then(|| self.view + off)
    }

    fn row<T: Copy>(&self, v: &Vector) -> Option<&[T]> {
        let (addr, len) = v.raw();
        if len == 0 {
            return Some(&[]);
        }
        let at = self.at(addr, (len as u64).checked_mul(size_of::<T>() as u64)?)?;
        if at % align_of::<T>() as u64 != 0 {
            return None;
        }
        // SAFETY: inside the committed part of the view, aligned; any bits make a `T` of these.
        Some(unsafe { std::slice::from_raw_parts(at as *const T, len) })
    }

    fn node(&self, addr: u64) -> Option<&Node> {
        let at = self.at(addr, size_of::<Node>() as u64)?;
        // SAFETY: inside the committed part of the view; all of its fields take any bits.
        (at % align_of::<Node>() as u64 == 0).then(|| unsafe { &*(at as *const Node) })
    }

    /// Every name of the list at `root`. `None`: it cannot be read whole.
    pub fn entries(&self, root: u64) -> Option<Vec<Entry>> {
        let at = self.at(root, size_of::<Vector>() as u64)?;
        // SAFETY: inside the committed part of the view.
        let list = unsafe { std::ptr::read_unaligned(at as *const Vector) };
        self.row::<Name>(&list)?
            .iter()
            .map(|n| {
                let text = self.at(n.text, n.len)?;
                // SAFETY: inside the committed part of the view.
                let text = unsafe { std::slice::from_raw_parts(text as *const u8, n.len as usize) };
                let a = &self.node(n.no)?.attr;
                Some(Entry {
                    path: std::str::from_utf8(text).ok()?.to_string(),
                    mode: a.mode,
                    uid: a.uid,
                    gid: a.gid,
                    mtime: (a.mtime.seg, a.mtime.nano),
                    ctime: (a.ctime.seg, a.ctime.nano),
                    node: n.no,
                })
            })
            .collect()
    }

    /// The content of a file or the target of a link (nothing for the rest), and its size. `None`:
    /// it cannot be had.
    pub fn content(&self, e: &Entry) -> Option<(u64, Content<'_>)> {
        let n = self.node(e.node)?;
        let mut content = Content {
            of: self,
            bytes: &[],
            segs: &[],
            step: n.step,
            at: 0,
            size: 0,
            open: None,
        };
        match e.mode & S_IFMT {
            S_IFLNK => {
                content.bytes = self.row::<u8>(&n.target)?;
                content.size = content.bytes.len() as u64;
            }
            S_IFREG if n.image != 0 => {
                let &(at, _, here) = self.images.iter().find(|&&(at, len, _)| {
                    n.image >= at && n.image.saturating_add(n.len) <= at + len
                })?;
                // SAFETY: inside the view of the image mapped here.
                content.bytes = unsafe {
                    std::slice::from_raw_parts((here + (n.image - at)) as *const u8, n.len as usize)
                };
                content.size = n.len;
            }
            S_IFREG => {
                content.segs = self.row::<Seg>(&n.segs)?;
                content.size = n.len;
                if n.step == 0 && content.size != 0 {
                    return None;
                }
            }
            _ => {}
        }
        Some((content.size, content))
    }
}

/// Reads a file from where its bytes are: a view of the image or the segments, a view at a time.
pub struct Content<'a> {
    of: &'a Foreign<'a>,
    bytes: &'a [u8],
    segs: &'a [Seg],
    step: u64,
    at: u64,
    size: u64,
    /// The segment being read: its index and view.
    open: Option<(u64, u64)>,
}

impl Content<'_> {
    fn view(&mut self, i: u64, seg: &Seg) -> io::Result<u64> {
        if let Some((_, view)) = self.open.filter(|o| o.0 == i) {
            return Ok(view);
        }
        self.close();
        let gone = || io::Error::other("a piece of a file of the container is gone");
        let held = self.of.row::<(u32, u32)>(&seg.copies).ok_or_else(gone)?;
        let sec = (self.of.open)(held).ok_or_else(gone)?;
        let view = section::map(&sec, 0, self.step, PAGE_READONLY, None).map_err(|_| gone())?;
        self.open = Some((i, view.base));
        Ok(view.base)
    }

    fn close(&mut self) {
        if let Some((_, view)) = self.open.take() {
            section::unmap(view);
        }
    }
}

impl Read for Content<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.size - self.at;
        if left == 0 || buf.is_empty() {
            return Ok(0);
        }
        if !self.bytes.is_empty() {
            let n = (buf.len() as u64).min(left) as usize;
            buf[..n].copy_from_slice(&self.bytes[self.at as usize..][..n]);
            self.at += n as u64;
            return Ok(n);
        }
        let (i, inside) = (self.at / self.step, self.at % self.step);
        let n = (buf.len() as u64).min(left).min(self.step - inside) as usize;
        // A hole, and what was never committed, reads as zeros.
        let seg = self.segs.get(i as usize).copied().filter(|s| s.id != 0);
        let there = seg.map_or(0, |s| {
            s.with.min(self.step).saturating_sub(inside).min(n as u64)
        });
        if let Some(seg) = seg.filter(|_| there > 0) {
            let view = self.view(i, &seg)?;
            // SAFETY: committed bytes of the segment.
            let from =
                unsafe { std::slice::from_raw_parts((view + inside) as *const u8, there as usize) };
            buf[..there as usize].copy_from_slice(from);
        }
        buf[there as usize..n].fill(0);
        self.at += n as u64;
        Ok(n)
    }
}

impl Drop for Content<'_> {
    fn drop(&mut self) {
        self.close();
    }
}
