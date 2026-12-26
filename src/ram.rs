//! File in RAM (temp FS). The content is an index of segments; each segment is a paging section
//! the size of the growth step, only reserved (`SEC_RESERVE`): address without memory.
//! Memory is charged (commit) as the file grows. Growing never copies or swaps a section:
//! it commits in the current segment or appends a segment to the index.
//!
//! Shared `mmap` builds a contiguous range from the segments (see `section`). Since
//! segments never change, the guest pointer stays valid while the file grows, and
//! `read`/`write` see the same memory. Mapping past the end of the file is allowed, as on
//! Linux: the segments stay reserved and come into existence when the file reaches them; before
//! that, access fails (on Linux, SIGBUS).
//!
//! Step: `ELFO_GROWS` = `kb:N`, `mb:N` or `gb:N` (rounded to a multiple of 64 KB; default
//! `mb:8`).
//!
//! Invariants:
//! - every committed byte beyond the file size is zero;
//! - a segment mapped by the guest (`Arc` of the section with more than one owner) is committed
//!   exactly up to the page at the end of the file: the first whole page beyond it faults on
//!   access, as on Linux.
//!
//! The name, the size and the index live in the memory common to the process tree (`common`): fork's
//! parent and child see the same file. One process of the container ([`holder`]) keeps each
//! section's handle and the others take theirs when they open the file: neither `fork` nor the end
//! of a process costs by the files there are, only by those that are open.
//!
//! Lock order: file TABLE -> mm STATE -> tree (`common`) -> bus -> this node. This node never
//! calls mm.
//!
//! A file of memory only one container reaches (its `tmpfs`, `/dev/shm`) moves to the bus when a
//! descriptor of it goes to another container ([`RamNode::migrate`]). The node left behind only
//! says where it went and is never freed: names, open files and attributes that point to it go on
//! from there.

pub mod common;
mod cursor;
pub mod foreign;
pub mod holder;
mod space;

pub use common::growth;
pub use cursor::Cursor;
pub use space::{RamEntry, Space, on_disk, shared_shm_size};

use crate::files::{Attr, Meta, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat};
use crate::mm::PAGE;
use crate::section::{self, GRAN, Section};
use crate::shape::{Shared, shapes, shared};
use crate::sys::errno::{ENOMEM, EPERM};
use common::Vector;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

/// Default growth step.
const STEP_DEFAULT: u64 = 2 << 20;
/// Limit of index positions, so an absurd offset becomes an error instead of exhausting memory.
const MAX_SEGMENTS: u64 = 1 << 22;

/// Step configured in `ELFO_GROWS`, read once.
fn step_configured() -> u64 {
    static STEP: OnceLock<u64> = OnceLock::new();
    *STEP.get_or_init(|| match std::env::var("ELFO_GROWS") {
        Err(_) => STEP_DEFAULT,
        Ok(v) => read_step(&v).unwrap_or_else(|| {
            eprintln!("[loader] ELFO_GROWS invalid ({v}); using mb:2");
            STEP_DEFAULT
        }),
    })
}

/// `kb:N`, `mb:N` or `gb:N`, rounded up to a multiple of 64 KB.
fn read_step(v: &str) -> Option<u64> {
    let (unit, n) = v.split_once(':')?;
    let places = match unit {
        "kb" => 10,
        "mb" => 20,
        "gb" => 30,
        _ => return None,
    };
    let bytes = n.parse::<u64>().ok()?.checked_mul(1 << places)?;
    if bytes == 0 || bytes > 1 << 40 {
        return None;
    }
    Some(bytes.next_multiple_of(GRAN))
}

/// A segment, in the common memory.
#[repr(C)]
#[derive(Clone, Copy)]
struct Seg {
    /// 0 = hole (zeros).
    id: u64,
    /// Bytes committed from the start of the segment.
    with: u64,
    /// Where a write put data: a bit for each [`part`] of the segment, and the end of the last page. What
    /// a mapping alone commits has no memory until it is touched.
    dirty: u64,
    top: u64,
    /// `(pid, handle)`: the section handles that keep the section alive while the file exists; only
    /// whoever releases the segment closes them. The [`holder`] of each container that reaches the
    /// file has one, and the processes take theirs from it when they open it (see [`lazy`]); in
    /// the bus, each process that has the file does.
    copies: Vector,
}
shared!(Seg {
    id,
    with,
    dirty,
    top,
    copies
});

/// What a bit of `Seg::dirty` stands for in a segment of `step`: whole pages.
fn part(step: u64) -> u64 {
    (step / 64).max(PAGE)
}

impl Seg {
    const HOLE: Seg = Seg {
        id: 0,
        with: 0,
        dirty: 0,
        top: 0,
        copies: Vector::EMPTY,
    };

    /// Bytes of memory the writes took, in a segment of `step`.
    fn written(&self, step: u64) -> u64 {
        (u64::from(self.dirty.count_ones()) * part(step)).min(self.top)
    }

    fn write(&mut self, step: u64, from: u64, to: u64) {
        let (a, b) = (from / part(step), to.div_ceil(part(step)));
        self.dirty |= (u64::MAX >> (64 - (b - a))) << a;
        self.top = self.top.max(to.next_multiple_of(PAGE));
    }

    /// `[from, to)` has no memory any more, for as much of it as a bit tells.
    fn forget(&mut self, step: u64, from: u64, to: u64) {
        let (a, b) = (from.div_ceil(part(step)), to / part(step));
        // What follows the last byte written is not there either.
        let b = if to >= self.top { 64 } else { b };
        if a < b {
            self.dirty &= !((u64::MAX >> (64 - (b - a))) << a);
        }
        if to >= self.top {
            self.top = self.top.min(from.next_multiple_of(PAGE));
        }
    }
}

/// What the OOM killer, which is outside, reads of a file it knows the address of.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Known {
    /// Never that of another file; 0 once it is gone.
    pub ino: u64,
    /// Times it lost bytes: what was seen touched may not be there.
    pub cuts: u64,
    /// Bytes of memory the writes to it took.
    pub written: u64,
}
shared!(Known { ino, cuts, written });

/// The stretches of the file at `no` where writes put data, `(offset, bytes)`, for the OOM killer:
/// `read` copies memory of a process that has the file.
pub fn written_in(no: u64, read: impl Fn(u64, *mut c_void, usize) -> bool) -> Vec<(u64, u64)> {
    let get = |field, to: *mut c_void, bytes| read(no + field as u64, to, bytes);
    let (mut step, mut segs) = (0u64, Vector::EMPTY);
    if !get(offset_of!(Node, step), (&raw mut step).cast(), 8)
        || !get(
            offset_of!(Node, segs),
            (&raw mut segs).cast(),
            size_of::<Vector>(),
        )
    {
        return Vec::new();
    }
    let mut all = vec![Seg::HOLE; segs.len()];
    let bytes = size_of_val(&all[..]);
    if all.is_empty() || !read(segs.home(), all.as_mut_ptr().cast(), bytes) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (i, s) in all.iter().enumerate() {
        for bit in (0..64).filter(|bit| s.dirty >> bit & 1 != 0) {
            let at = bit * part(step);
            let bytes = part(step).min(s.top.saturating_sub(at));
            out.push((i as u64 * step + at, bytes));
        }
    }
    out
}

/// Whether the file at `no` is still there for process `pid`, which ended: it counts as one that has it,
/// or the file is being deleted. For the OOM killer: `read` copies memory of a process of the
/// container.
pub fn keeps(no: u64, pid: u32, read: impl Fn(u64, *mut c_void, usize) -> bool) -> bool {
    let (mut known, mut owners) = (Known::default(), Vector::EMPTY);
    let at = no + offset_of!(Node, owners) as u64;
    if !read(no, (&raw mut known).cast(), size_of::<Known>())
        || known.ino == 0
        || !read(at, (&raw mut owners).cast(), size_of::<Vector>())
    {
        return false;
    }
    if owners.len() == 0 {
        let mut names = 0u64;
        let at = no + offset_of!(Node, names) as u64;
        return read(at, (&raw mut names).cast(), 8) && names == 0;
    }
    // Read while it may change: no more than the processes there can be.
    let mut all = vec![0u32; owners.len().min(4096)];
    let bytes = size_of_val(&all[..]);
    read(owners.home(), all.as_mut_ptr().cast(), bytes) && all.contains(&pid)
}

/// The file, in the common memory.
#[repr(C)]
struct Node {
    /// First, for the killer to find it.
    known: Known,
    attr: Attr,
    step: u64,
    /// File size, as the guest sees it (`fstat`, `lseek`).
    len: u64,
    /// Names that point to it.
    names: u64,
    /// Processes that have it open or mapped (pids).
    owners: Vector,
    /// Index = offset / step.
    segs: Vector,
    /// Target, if it is a symbolic link.
    target: Vector,
    /// `fcntl` seals (`F_SEAL_*`).
    seals: u32,
    /// A descriptor of it went to another container, and the file is now guarded by the lock
    /// of the bus too.
    crossed: u32,
    /// Where the content is while nothing changed it: in the image, mapped read-only at the same
    /// address in every process of the tree. 0 = in the segments. `len` bytes long.
    image: u64,
    /// The file on an NFS server this is (see [`crate::nfs::client`]); 0 = none.
    remote: u64,
    /// The server's mark of the content last seen.
    change: u64,
    /// The node in the bus the file moved to; 0 = the file is here.
    moved: AtomicU64,
    /// For a file moved to the bus: where it was, and the roots of the containers that reach it
    /// by name, whose processes must hold its segments too. The names end with the last one.
    origin: u64,
    homes: Vector,
    /// Its place in [`Lists::nodes`], and in [`Lists::held`] counting from 1 (0 = not there).
    listed: u32,
    held: u32,
}
shared!(Node {
    known,
    attr,
    step,
    len,
    names,
    owners,
    segs,
    target,
    seals,
    crossed,
    image,
    remote,
    change,
    moved,
    origin,
    homes,
    listed,
    held,
});

/// A block of the common memory is a power of two, and each file takes one of these.
const _: () = assert!(size_of::<Node>() <= 256);

/// Kept with the seals: see [`RamNode::unnamed`].
const UNNAMED: u32 = 1 << 31;
/// The same: see [`RamNode::define_cached`].
const CACHED: u32 = 1 << 30;
/// The same: the segments have what the image has, for the mappings that change neither.
const COPIED: u32 = 1 << 29;
/// What is kept with the seals and is not one.
const MARKS: u32 = UNNAMED | CACHED | COPIED;
const SEAL_SEAL: u32 = 1;
const SEAL_SHRINK: u32 = 2;
const SEAL_GROW: u32 = 4;
const SEAL_WRITE: u32 = 8;
const SEAL_WRITE_FUTURE: u32 = 0x10;

/// What there is in a heap.
#[repr(C)]
struct Lists {
    /// The files.
    nodes: Vector,
    /// Those that have owners: what fork and the sweep look at.
    held: Vector,
    /// The positions of the open files: the address of a [`Vector`] (0 = none yet).
    positions: u64,
}
shared!(Lists {
    nodes,
    held,
    positions
});

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Seg, Node, Lists);

fn lists(near: u64) -> &'static mut Lists {
    let p = common::nodes_root(near);
    // SAFETY: header field; zero means "not created yet".
    unsafe {
        if *p == 0 {
            *p = common::sure(|| common::allocate_of::<Lists>(near));
        }
        &mut *(*p as *mut Lists)
    }
}

/// All the files that exist in the heap of `near`. With the lock held.
fn all(near: u64) -> &'static mut Vector {
    &mut lists(near).nodes
}

/// Puts the new file at `no` in the list of its heap. With the lock held.
fn list(no: u64) -> Option<()> {
    let nodes = all(no);
    nodes.push(no)?;
    // SAFETY: a new node.
    unsafe { (*(no as *mut Node)).listed = nodes.len() as u32 - 1 };
    Some(())
}

/// Takes the file at `no` out of the list of its heap.
fn unlist(no: u64) {
    // SAFETY: a live node, in the list.
    let i = unsafe { (*(no as *const Node)).listed };
    let nodes = all(no);
    nodes.swap_remove::<u64>(i as usize);
    // SAFETY: the nodes vector is of u64, of live nodes.
    if let Some(&moved) = unsafe { nodes.slice::<u64>() }.get(i as usize) {
        // SAFETY: as above.
        unsafe { (*(moved as *mut Node)).listed = i };
    }
}

/// The file at `no` has an owner. With the lock held.
fn hold(no: u64) {
    // SAFETY: a live node.
    let n = unsafe { &mut *(no as *mut Node) };
    if n.held == 0 {
        let held = &mut lists(no).held;
        common::sure(|| held.push(no));
        n.held = held.len() as u32;
    }
}

/// The file at `no` has no owners any more.
fn let_go(no: u64) {
    // SAFETY: a live node.
    let n = unsafe { &mut *(no as *mut Node) };
    n.owners.release::<u32>();
    if n.held == 0 {
        return;
    }
    let i = std::mem::take(&mut n.held);
    let held = &mut lists(no).held;
    held.swap_remove::<u64>(i as usize - 1);
    // SAFETY: the vector is of u64, of live nodes.
    if let Some(&moved) = unsafe { held.slice::<u64>() }.get(i as usize - 1) {
        // SAFETY: as above.
        unsafe { (*(moved as *mut Node)).held = i };
    }
}

/// The lock of the heap at `base` was left by a process that was killed: the lists of files may be
/// half changed, and are made again from the files. With the lock held.
fn mend(base: u64) {
    // SAFETY: header field.
    if unsafe { *common::nodes_root(base) } == 0 {
        return;
    }
    // SAFETY: a node of the list, which is live.
    let node = |no: u64| unsafe { &mut *(no as *mut Node) };
    let Lists { nodes, held, .. } = lists(base);
    // One on its way to the place of another is in both: its last place is the one that counts.
    // SAFETY: the vector is of u64.
    for (i, &no) in unsafe { nodes.slice::<u64>() }.iter().enumerate() {
        node(no).listed = i as u32;
    }
    let mut i = 0;
    nodes.retain(|&no: &u64| {
        i += 1;
        node(no).listed == i - 1
    });
    held.retain(|_: &u64| false);
    // SAFETY: as above.
    for (i, &no) in unsafe { nodes.slice::<u64>() }.iter().enumerate() {
        let n = node(no);
        (n.listed, n.held) = (i as u32, 0);
        // Without a name or an owner it was about to be deleted: the next sweep does it.
        if n.owners.len() != 0 || n.names == 0 {
            hold(no);
        }
    }
}

/// This process's segment: the section and the loader's view of it.
struct Local {
    id: u64,
    /// Each guest mapping keeps a clone; while there is one, there are pages in view.
    sec: Arc<Section>,
    view: u64,
}

impl Drop for Local {
    fn drop(&mut self) {
        section::unmap(self.view);
    }
}

/// Where the node at `no` is now. `no` is a node, or what one left behind when it moved.
fn follow(no: u64) -> u64 {
    // SAFETY: a live node or a forwarder, which is never freed.
    let moved = unsafe { &(*(no as *const Node)).moved }.load(Ordering::Acquire);
    if moved == 0 {
        return no;
    }
    // Maps the bus if this process has not.
    common::in_bus(moved);
    moved
}

/// The locks that guard the file that is or was at `no`, and its address now.
fn locked_at(no: u64) -> (common::Lock, Option<common::BusLock>, u64) {
    let own = common::lock();
    // Under the lock: a file does not move while it is held.
    let no = follow(no);
    (own, common::in_bus(no).then(common::bus_lock), no)
}

/// The attributes at `a`, an address inside a node, with the locks that guard them now.
pub(crate) fn attributes(a: u64) -> ((common::Lock, Option<common::BusLock>), *mut Attr) {
    let offset = std::mem::offset_of!(Node, attr) as u64;
    let (own, bus, no) = locked_at(a - offset);
    ((own, bus), (no + offset) as *mut Attr)
}

/// Copies the vector `from` into `to`, which is empty and already where it will stay.
fn copy_vector<T: Copy + Shared>(from: &Vector, to: &mut Vector) -> Option<()> {
    *to = Vector::EMPTY;
    to.room::<T>(from.len())?;
    // SAFETY: `from` was filled with `T`.
    for &x in unsafe { from.slice::<T>() }.iter() {
        to.push(x)?;
    }
    Some(())
}

/// Whether some process of the container of root `root` still runs.
fn home_alive(root: u32) -> bool {
    !crate::tree::gone(root) || !crate::tree::pids_of(root).is_empty()
}

/// Whether some process of the containers of roots `homes` still runs.
pub(crate) fn any_alive(homes: &Vector) -> bool {
    // SAFETY: the vector is of u32.
    unsafe { homes.slice::<u32>() }
        .iter()
        .any(|&root| home_alive(root))
}

/// Adds this container to `homes`, dropping those that ended.
pub(crate) fn join_homes(homes: &mut Vector) {
    homes.retain(|&root: &u32| home_alive(root));
    common::sure(|| homes.push(crate::tree::root()));
}

/// A file in RAM, as seen by this process. There is only one per file.
pub struct RamNode {
    /// Its address, or that of what it left behind: see [`RamNode::no`].
    no: AtomicU64,
    pub meta: Meta,
    local: Mutex<Vec<Option<Local>>>,
}

static NOS: Mutex<BTreeMap<u64, Weak<RamNode>>> = Mutex::new(BTreeMap::new());

fn nodes() -> MutexGuard<'static, BTreeMap<u64, Weak<RamNode>>> {
    NOS.lock().expect("RAM files mutex poisoned")
}

fn self_pid() -> u32 {
    std::process::id()
}

/// Process `pid` has the file at `no`. With the lock held.
fn enter(no: u64, pid: u32) {
    // SAFETY: a live node.
    let owners = &mut unsafe { &mut *(no as *mut Node) }.owners;
    // SAFETY: the owners vector is of u32.
    if !unsafe { owners.slice::<u32>() }.contains(&pid) {
        common::sure(|| owners.push_of(pid, |&p| p));
    }
    hold(no);
}

fn leave(owners: &mut Vector, mut holds: impl FnMut(u32) -> bool) {
    let mut i = owners.len();
    while i > 0 {
        i -= 1;
        // SAFETY: same; `i` within the vector.
        if !holds(unsafe { owners.slice::<u32>() }[i]) {
            owners.remove::<u32>(i);
        }
    }
}

/// Whether only the [`holder`] of each container has the handles of the file at `near`: handing
/// every section to every process makes `fork` slower with each file. Files in the memory of all
/// containers keep the handles in the processes that have them.
fn lazy(near: u64) -> bool {
    !common::in_bus(near)
}

/// A handle of this process to a segment, from one of the processes that hold it.
fn open_held(copies: &Vector) -> Option<Section> {
    // SAFETY: vector of (pid, handle).
    let held = unsafe { copies.slice::<(u32, u32)>() };
    match held.iter().find(|c| c.0 == self_pid()) {
        Some(c) => section::duplicate_local(c.1).ok(),
        None => held
            .iter()
            .find_map(|&(pid, h)| section::take_from(pid, h))
            .map(Section::owned),
    }
}

/// Delivers the section to the processes that keep it.
fn distribute(
    sec: &Section,
    copies: &mut Vector,
    owners: &mut Vector,
    homes: &Vector,
) -> Option<()> {
    if lazy(copies.home()) {
        let holders = common::holders(copies.home());
        copies.room::<(u32, u32)>(holders.len())?;
        for pid in holders {
            if let Some(h) = sec.keep_in(pid) {
                copies.push((pid, h))?;
            }
        }
        // Held by nobody, it would be gone with this call.
        return (copies.len() != 0).then_some(());
    }
    let mut pids = common::processes(copies.home());
    // What is in the bus is held by processes of other containers too.
    let holders = if common::in_bus(copies.home()) {
        // SAFETY: the owners vector is of u32.
        let mut all = unsafe { owners.slice::<u32>() }.to_vec();
        // And by name in the containers it was moved from.
        // SAFETY: the homes vector is of u32.
        for &root in unsafe { homes.slice::<u32>() }.iter() {
            if !crate::tree::gone(root) {
                all.push(root);
            }
            all.extend(crate::tree::pids_of(root));
        }
        all
    } else {
        Vec::new()
    };
    for pid in holders.into_iter().chain([self_pid()]) {
        if pid != 0 && !pids.contains(&pid) {
            pids.push(pid);
        }
    }
    copies.room::<(u32, u32)>(pids.len())?;
    for pid in pids {
        if let Some(h) = sec.delivery(pid) {
            copies.push((pid, h))?;
        }
    }
    Some(())
}

/// Releases the segment: closes the section in each process. With the lock held.
fn release_seg(s: &mut Seg) {
    if s.id == 0 {
        return;
    }
    let alive = if lazy(s.copies.home()) {
        common::holders(s.copies.home())
    } else {
        common::processes(s.copies.home())
    };
    // SAFETY: the copies vector is of (pid, handle).
    for &(pid, h) in unsafe { s.copies.slice::<(u32, u32)>() }.iter() {
        if pid == self_pid()
            || alive.contains(&pid)
            || common::in_bus(s.copies.home()) && !crate::tree::gone(pid)
        {
            section::close_in(pid, h);
        }
    }
    s.copies.release::<(u32, u32)>();
    *s = Seg::HOLE;
}

/// Another process also has the file: one of its segments cannot be swapped or released, or the
/// mapping over there would be left looking at the old section. It is zeroed in place.
fn shared(n: &Node) -> bool {
    n.owners.len() > 1
}

/// Zeroes [a, b) of segment `i` (within what is committed) and returns the physical pages.
fn zero(n: &mut Node, l: &mut Vec<Option<Local>>, i: usize, a: u64, b: u64) -> Result<(), i64> {
    // SAFETY: vector of Seg; `i` exists.
    let with = (unsafe { n.segs.slice::<Seg>() })[i].with;
    let (a, b) = (a.min(with), b.min(with));
    if a < b {
        n.lose(i, a, b);
        let v = local(n, l, i)?.view;
        // SAFETY: [a, b) is committed in the segment's view.
        unsafe { std::ptr::write_bytes((v + a) as *mut u8, 0, (b - a) as usize) };
        section::discard(v + a, b - a);
    }
    Ok(())
}

/// Gives back the memory of a node, but not what its segments hold.
fn release_node(n: &mut Node, no: u64) {
    // SAFETY: the segments vector is of Seg.
    for s in unsafe { n.segs.slice::<Seg>() } {
        s.copies.release::<(u32, u32)>();
    }
    n.segs.release::<Seg>();
    n.owners.release::<u32>();
    n.target.release::<u8>();
    n.homes.release::<u32>();
    n.known.ino = 0;
    common::release_of::<Node>(no);
}

/// Deletes the file if nobody else names it or has it open. With the lock held.
fn maybe_delete(no: u64) {
    // SAFETY: live node (it is in `all`).
    let n = unsafe { &mut *(no as *mut Node) };
    if n.owners.len() != 0 {
        return;
    }
    let_go(no);
    if n.names != 0 && (n.origin == 0 || any_alive(&n.homes)) {
        return;
    }
    crate::nfs::client::forget(n.remote);
    // SAFETY: the segments vector is of Seg.
    for s in unsafe { n.segs.slice::<Seg>() } {
        release_seg(s);
    }
    unlist(no);
    release_node(n, no);
}

/// The files of every heap this process maps that a fork, or the end of a process, may change:
/// those with owners and, in the bus, all.
fn listed() -> Vec<u64> {
    common::bases()
        .into_iter()
        .flat_map(|h| {
            let list = if lazy(h) { &lists(h).held } else { all(h) };
            // SAFETY: both vectors are of u64.
            unsafe { list.slice::<u64>() }.to_vec()
        })
        .collect()
}

/// A container that joins an IPC namespace or mounts a `tmpfs` volume has its [`holder`] take a
/// handle to every segment there is in what it shares (`heap`), so that they last as long as it
/// does.
pub fn adopt(heap: u64) {
    let _t = common::lock();
    let _b = common::bus_lock();
    let holder = holder::pid();
    // SAFETY: the nodes vector is of u64.
    let mut nodes = unsafe { all(heap).slice::<u64>() }.to_vec();
    // And the files moved from there to the bus, which the container reaches by name. A heap
    // fills a gigabyte of addresses of its own.
    // SAFETY: the nodes vector is of u64.
    for &no in unsafe { all(common::bus_base()).slice::<u64>() }.iter() {
        // SAFETY: node from the list.
        let n = unsafe { &mut *(no as *mut Node) };
        if n.origin != 0 && n.origin >> 30 == heap >> 30 && any_alive(&n.homes) {
            join_homes(&mut n.homes);
            nodes.push(no);
        }
    }
    for no in nodes {
        // SAFETY: node from the list.
        let n = unsafe { &mut *(no as *mut Node) };
        // SAFETY: vector of Seg.
        for s in unsafe { n.segs.slice::<Seg>() } {
            if s.id == 0 {
                continue;
            }
            if !lazy(no) {
                own_copy(&mut s.copies);
                continue;
            }
            // SAFETY: vector of (pid, handle).
            if unsafe { s.copies.slice::<(u32, u32)>() }
                .iter()
                .any(|c| c.0 == holder)
            {
                continue;
            }
            if let Some(h) = open_held(&s.copies).and_then(|sec| sec.keep_in(holder)) {
                common::sure(|| s.copies.push_of((holder, h), |c| c.0));
            }
        }
    }
}

/// This process's handle to a segment, taken from a process that holds one if need be.
fn own_copy(copies: &mut Vector) -> Option<u32> {
    // SAFETY: vector of (pid, handle).
    let held = unsafe { copies.slice::<(u32, u32)>() };
    if let Some(c) = held.iter().find(|c| c.0 == self_pid()) {
        return Some(c.1);
    }
    let h = held
        .iter()
        .copied()
        .find_map(|(pid, h)| section::take_from(pid, h))?;
    common::sure(|| copies.push_of((self_pid(), h), |c| c.0));
    Some(h)
}

/// Which processes still run, asked once: a container has thousands of files, all of them with
/// the same few processes.
#[derive(Default)]
struct Living {
    /// Those that map each heap.
    heaps: BTreeMap<Option<u64>, Vec<u32>>,
    /// Those of other containers that hold something in the bus.
    others: BTreeMap<u32, bool>,
}

impl Living {
    /// Whether process `pid`, listed in the file at `no`, still runs.
    fn has(&mut self, no: u64, pid: u32) -> bool {
        self.heaps
            .entry(common::heap_base(no))
            .or_insert_with(|| {
                let mut alive = common::processes(no);
                alive.push(self_pid());
                alive
            })
            .contains(&pid)
            || common::in_bus(no)
                && *self
                    .others
                    .entry(pid)
                    .or_insert_with(|| !crate::tree::gone(pid))
    }
}

/// Removes the owners that died without notice (SIGKILL) and deletes what is left with nobody.
pub fn scan() {
    let _t = common::lock();
    // What is in the bus must not go between being listed and being looked at.
    let _b = common::mapped_bus().map(|_| common::bus_lock());
    let mut living = Living::default();
    // The copy allows deleting during the loop.
    for no in listed() {
        // SAFETY: node from the list.
        leave(&mut unsafe { &mut *(no as *mut Node) }.owners, |p| {
            // 0: a descriptor on its way via `SCM_RIGHTS`.
            p == 0 || living.has(no, p)
        });
        maybe_delete(no);
    }
}

/// The files this process has open, where they are now, in order.
fn open_here() -> Vec<u64> {
    let mut open: Vec<u64> = nodes()
        .iter()
        .filter(|(_, w)| w.strong_count() > 0)
        .map(|(&no, _)| follow(no))
        .collect();
    open.sort_unstable();
    open
}

/// Before a fork, with the lock held until [`to_child`]: makes room for the child in all that it
/// writes, while the fork can still be refused.
pub fn before_fork() -> Option<()> {
    let _t = common::lock();
    // Before there is a second process that could make its own.
    holder::pid();
    let open = open_here();
    let _b = common::mapped_bus().map(|_| common::bus_lock());
    for no in open {
        // SAFETY: an open file is a live node.
        unsafe { &mut *(no as *mut Node) }
            .owners
            .room_of(|&p: &u32| p)?;
    }
    for no in listed() {
        if lazy(no) {
            continue;
        }
        // SAFETY: node from the list; vector of Seg.
        for s in unsafe { (*(no as *mut Node)).segs.slice::<Seg>() } {
            if s.id != 0 {
                s.copies.room_of(|c: &(u32, u32)| c.0)?;
            }
        }
    }
    cursor::before_fork()
}

/// In the parent, right after fork and still under the lock: the child starts holding what it inherited (open
/// files, sections and positions). The inherited handles have the same value in the child as they have here.
pub fn to_child(child: u32) {
    let _t = common::lock();
    // Following the files that moved maps the bus, before it is locked and listed.
    let open = open_here();
    let _b = common::mapped_bus().map(|_| common::bus_lock());
    let mut living = Living::default();
    for no in listed() {
        // SAFETY: node from the list.
        let n = unsafe { &mut *(no as *mut Node) };
        // A dead process may have had the same pid.
        leave(&mut n.owners, |p| p != child);
        if open.binary_search(&no).is_ok() {
            enter(no, child);
        }
        if lazy(no) {
            continue;
        }
        // SAFETY: vector of Seg.
        for s in unsafe { n.segs.slice::<Seg>() } {
            // Windows closed the handles of a process when it ended, and nothing told this list:
            // without this, each segment would keep an entry for every process there ever was.
            let mut my = None;
            s.copies.retain(|&(pid, h): &(u32, u32)| {
                if pid == self_pid() {
                    my = Some(h);
                }
                pid != child && living.has(no, pid)
            });
            if let Some(h) = my.filter(|&h| section::inherited(h)) {
                common::sure(|| s.copies.push((child, h)));
            }
        }
    }
    cursor::to_child(child);
}

/// A number no other file or segment ever had, in any container of any store (inodes and
/// segments): see [`common::numbers`]. Made from the process's, two files got one when Windows
/// gave the process number again.
fn new_id() -> u64 {
    let last = common::numbers();
    if last.load(Ordering::Relaxed) == 0 {
        // The count goes with the last container, and what is named by these numbers may outlast
        // it: it begins at the time, in sixteenths of a second since
        // 2025, each with room for a million. It stays below 2^53, which a double can hold.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let begin = (now.saturating_sub(1_735_689_600_000) * 2 / 125).max(1) << 20;
        let _ = last.compare_exchange(0, begin, Ordering::Relaxed, Ordering::Relaxed);
    }
    last.fetch_add(1, Ordering::Relaxed) + 1
}

/// Splits [off, off+n) across the segments: (index, offset within the segment, bytes).
fn pieces(step: u64, off: u64, n: u64) -> impl Iterator<Item = (usize, u64, u64)> {
    let mut pos = off;
    let end = off + n;
    std::iter::from_fn(move || {
        if pos >= end {
            return None;
        }
        let i = pos / step;
        let inside = pos % step;
        let take = (step - inside).min(end - pos);
        pos += take;
        Some((i as usize, inside, take))
    })
}

/// The loader's view of a whole segment. `cached`: see [`Node::is_cache`].
fn view_of(sec: &Section, step: u64, cached: bool) -> Result<u64, i64> {
    let place = match cached {
        true => section::CACHE,
        false => section::FILES,
    };
    section::map_in(place, sec, step)
}

/// Segment `i` (which exists) as this process sees it, opening it the first time.
fn local<'a>(n: &mut Node, l: &'a mut Vec<Option<Local>>, i: usize) -> Result<&'a Local, i64> {
    // SAFETY: vector of Seg; `i` exists.
    let s = unsafe { n.segs.slice::<Seg>() }[i];
    if l.len() <= i {
        l.resize_with(i + 1, || None);
    }
    if l[i].as_ref().is_none_or(|x| x.id != s.id) {
        // SAFETY: vector of Seg; `i` exists.
        let copies = &mut unsafe { n.segs.slice::<Seg>() }[i].copies;
        let sec = if lazy(copies.home()) {
            open_held(copies).ok_or(-ENOMEM)?
        } else {
            section::duplicate_local(own_copy(copies).ok_or(-ENOMEM)?)?
        };
        let base = view_of(&sec, n.step, n.is_cache())?;
        l[i] = Some(Local {
            id: s.id,
            sec: Arc::new(sec),
            view: base,
        });
    }
    Ok(l[i].as_ref().expect("segment opened above"))
}

/// Creates segment `i`, if it is a hole.
fn create_seg(n: &mut Node, i: usize) -> Result<(), i64> {
    // SAFETY: vector of Seg; `i` exists.
    let s = &mut unsafe { n.segs.slice::<Seg>() }[i];
    if s.id != 0 {
        return Ok(());
    }
    let sec = section::create_reserve(n.step)?;
    s.id = new_id();
    s.with = 0;
    if distribute(&sec, &mut s.copies, &mut n.owners, &n.homes).is_none() {
        release_seg(s);
        return Err(-ENOMEM);
    }
    Ok(())
}

/// Commit up to `until` bytes of the segment (never reduces).
fn commit(n: &mut Node, l: &mut Vec<Option<Local>>, i: usize, until: u64) -> Result<(), i64> {
    let view = local(n, l, i)?.view;
    // SAFETY: vector of Seg; `i` exists.
    let s = &mut unsafe { n.segs.slice::<Seg>() }[i];
    if until > s.with {
        section::commit(view + s.with, until - s.with)?;
        s.with = until;
    }
    Ok(())
}

/// Replaces segment `i` with one holding only the first `stay` bytes.
fn redo_segment(n: &mut Node, l: &mut Vec<Option<Local>>, i: usize, stay: u64) -> Result<(), i64> {
    local(n, l, i)?;
    let stale = l[i].take().expect("segment open");
    // SAFETY: vector of Seg; `i` exists.
    let mut old = unsafe { n.segs.slice::<Seg>() }[i];
    // SAFETY: same.
    (unsafe { n.segs.slice::<Seg>() })[i] = Seg::HOLE;
    if let Err(e) = create_seg(n, i) {
        // SAFETY: same; the segment stays as it was.
        (unsafe { n.segs.slice::<Seg>() })[i] = old;
        return Err(e);
    }
    commit(n, l, i, stay.next_multiple_of(PAGE))?;
    let new = local(n, l, i)?.view;
    // SAFETY: [0, stay) is committed in both segments, which are distinct.
    unsafe {
        std::ptr::copy_nonoverlapping(stale.view as *const u8, new as *mut u8, stay as usize);
    }
    // SAFETY: same.
    let now = &mut unsafe { n.segs.slice::<Seg>() }[i];
    (now.dirty, now.top) = (old.dirty, old.top);
    let step = n.step;
    n.lose(i, stay, step);
    release_seg(&mut old);
    Ok(())
}

/// How many times a file in memory lost bytes, in every container: they may share it.
pub fn cuts() -> u64 {
    // SAFETY: a field of the bus, only touched atomically.
    unsafe { (*common::bus()).cuts.load(Ordering::Acquire) }
}

/// Counts one of those when dropped: after it was done, or left halfway by an error.
struct Cut;

impl Drop for Cut {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { (*common::bus()).cuts.fetch_add(1, Ordering::Release) };
    }
}

/// Keeps only the first `stay` bytes of segment `i`. A section's commit only comes back when it
/// is closed: if there is something to give back, the beginning is copied to a new segment.
fn cut_segment(n: &mut Node, l: &mut Vec<Option<Local>>, i: usize, stay: u64) -> Result<(), i64> {
    let pages = stay.next_multiple_of(PAGE);
    // SAFETY: vector of Seg; `i` exists.
    let with = unsafe { n.segs.slice::<Seg>() }[i].with;
    // It only pays to copy if the excess exceeds a grain. The views of whoever mapped the file do not
    // go past its end: `mm` redoes them after the syscall.
    if with >= pages + GRAN && !shared(n) {
        redo_segment(n, l, i, stay)?;
    } else if with > stay {
        zero(n, l, i, stay, with)?;
    }
    Ok(())
}

impl Node {
    /// A write put data in `[a, b)` of segment `i`.
    fn gain(&mut self, i: usize, a: u64, b: u64) {
        // SAFETY: vector of Seg; `i` exists.
        let s = &mut unsafe { self.segs.slice::<Seg>() }[i];
        let before = s.written(self.step);
        s.write(self.step, a, b);
        let more = s.written(self.step) - before;
        if more != 0 {
            self.known.written += more;
            if !self.is_cache() {
                crate::files::took(more);
            }
        }
    }

    /// `[a, b)` of segment `i` has no memory any more.
    fn lose(&mut self, i: usize, a: u64, b: u64) {
        // SAFETY: vector of Seg; `i` exists.
        let s = &mut unsafe { self.segs.slice::<Seg>() }[i];
        let before = s.written(self.step);
        s.forget(self.step, a, b);
        let less = before - s.written(self.step);
        self.known.written -= less;
        self.known.cuts += 1;
        if !self.is_cache() {
            crate::files::gave_back(less);
        }
    }

    /// Its pages are cache on Linux: of a file of the container's root, or of a server.
    fn is_cache(&self) -> bool {
        self.seals & CACHED != 0 || self.remote != 0
    }

    /// Whether the container of root process `root` reaches this file of the bus.
    fn is_of(&self, root: u32) -> bool {
        // SAFETY: the vectors are of u32.
        let (homes, owners) = unsafe { (self.homes.slice::<u32>(), self.owners.slice::<u32>()) };
        homes.contains(&root)
            || !owners.is_empty() && {
                let mine = crate::tree::pids();
                owners.iter().any(|p| mine.contains(p))
            }
    }
}

/// Bytes of memory the writes to the files of the container took: `tmpfs` mounts, `/dev/shm`,
/// memfd. What only a mapping touched is not in it, and the OOM killer finds it.
pub fn written() -> u64 {
    let (_t, _b) = (common::lock(), common::bus_lock());
    let root = crate::tree::root();
    let mut sum = 0;
    for base in common::bases() {
        // SAFETY: the nodes vector is of u64, of live nodes.
        for &no in unsafe { all(base).slice::<u64>() }.iter() {
            // SAFETY: a live node, with the locks held.
            let n = unsafe { &*(no as *const Node) };
            if n.known.written != 0 && !n.is_cache() && (!common::in_bus(no) || n.is_of(root)) {
                sum += n.known.written;
            }
        }
    }
    sum
}

impl RamNode {
    /// Whether the container of root `root` reaches this file: it is in a volume it mounts, or
    /// it has no name and is in the memory all containers have.
    pub fn reached_by(&self, root: u32) -> bool {
        let no = self.no();
        common::in_bus(no) || common::volume_of(no, root)
    }

    /// The address of the file now: it changes once, if the file moves to the bus.
    fn no(&self) -> u64 {
        follow(self.no.load(Ordering::Relaxed))
    }

    /// The locks that guard the file where it is now, and its address.
    fn locked(&self) -> (common::Lock, Option<common::BusLock>, u64) {
        locked_at(self.no.load(Ordering::Relaxed))
    }

    /// Moves the file to the memory all containers have, before a descriptor of it goes to a
    /// container that does not reach it. The descriptors, mappings and names of this container
    /// follow it.
    pub fn migrate(&self) -> Result<(), i64> {
        let _t = common::lock();
        let _b = common::bus_lock();
        let old = self.no();
        if common::in_bus(old) {
            return Ok(());
        }
        // The image is only mapped in this container.
        self.with(Self::own)?;
        let new = common::allocate_of::<Node>(common::bus_base()).ok_or(-ENOMEM)?;
        // SAFETY: two distinct nodes; the old one is live and the new block is this call's.
        let (n, m) = unsafe {
            std::ptr::copy_nonoverlapping(old as *const u8, new as *mut u8, size_of::<Node>());
            (&mut *(old as *mut Node), &mut *(new as *mut Node))
        };
        (m.owners, m.target, m.segs, m.homes) =
            (Vector::EMPTY, Vector::EMPTY, Vector::EMPTY, Vector::EMPTY);
        let private = common::ipc_namespace().is_none() && common::heap_base(old).is_none();
        let homes = if private {
            vec![crate::tree::root()]
        } else {
            common::members(old)
        };
        let copied = (|| {
            copy_vector::<u32>(&n.owners, &mut m.owners)?;
            copy_vector::<u8>(&n.target, &mut m.target)?;
            // SAFETY: vector of Seg.
            for (i, s) in unsafe { n.segs.slice::<Seg>() }.iter().enumerate() {
                let copy = Seg {
                    copies: Vector::EMPTY,
                    ..*s
                };
                m.segs.push(copy)?;
                // SAFETY: the element just pushed, where its copies stay.
                let to = &mut unsafe { m.segs.slice::<Seg>() }[i].copies;
                copy_vector::<(u32, u32)>(&s.copies, to)?;
            }
            for &root in &homes {
                m.homes.push(root)?;
            }
            list(new)
        })();
        if copied.is_none() {
            release_node(m, new);
            return Err(-ENOMEM);
        }
        m.origin = old;
        m.crossed = 1;
        m.held = 0;
        hold(new);
        // SAFETY: vector of Seg; the handles are the new node's now.
        for s in unsafe { n.segs.slice::<Seg>() } {
            s.copies.release::<(u32, u32)>();
        }
        unlist(old);
        let_go(old);
        n.target.release::<u8>();
        n.segs.release::<Seg>();
        n.moved.store(new, Ordering::Release);
        Ok(())
    }

    /// The position of a new open description of the file, where every container that reaches
    /// the file can use it.
    pub fn cursor(&self) -> Result<Arc<Cursor>, i64> {
        Cursor::near(self.no())
    }

    pub fn new() -> Result<Arc<RamNode>, i64> {
        RamNode::create(0, S_IFREG | 0o644, step_configured())
    }

    /// File, directory or link, depending on the type in `mode`. No name yet.
    pub fn with_mode(mode: u32) -> Result<Arc<RamNode>, i64> {
        RamNode::create(0, mode, step_configured())
    }

    /// The same, in the memory that holds `near` (that of a `tmpfs` volume).
    fn near(near: u64, mode: u32) -> Result<Arc<RamNode>, i64> {
        RamNode::create(near, mode, step_configured())
    }

    #[cfg(test)]
    fn with_step(step: u64) -> Arc<RamNode> {
        RamNode::create(0, S_IFREG | 0o644, step).expect("common memory")
    }

    /// A file without a name (memfd, the counter of an eventfd, the state of a timerfd), made
    /// where the processes of another container can use it when it is sent to them.
    pub fn passable() -> Result<Arc<RamNode>, i64> {
        RamNode::near(common::bus_base(), S_IFREG | 0o644)
    }

    /// The locks that guard a counter kept in the file (eventfd, timerfd): the container's,
    /// and the bus's only once another container has it. The bus lock is one for all
    /// containers, so taking it for the others would make them wait for each other.
    pub fn held_lock(&self) -> (common::Lock, Option<common::BusLock>) {
        let own = common::lock();
        let no = self.no();
        if !common::in_bus(no) {
            return (own, None);
        }
        // SAFETY: a live node; `crossed` is set with this lock held, or before the other
        // container has the file.
        let crossed = unsafe { (*(no as *const Node)).crossed } != 0;
        (own, crossed.then(common::bus_lock))
    }

    /// Copies the counter out of, or into, the memory this process already mapped, under
    /// [`Self::held_lock`]. `false`: it has not yet, and must go the whole way.
    fn counter(&self, len: usize, copy: impl FnOnce(*mut u8)) -> bool {
        let _t = self.held_lock();
        let local = self.local.lock().expect("RAM file mutex poisoned");
        // SAFETY: a live node, whose segments stay where they are: it was written when made and
        // never grows.
        let n = unsafe { &mut *(self.no() as *mut Node) };
        // SAFETY: vector of Seg.
        let seg = unsafe { n.segs.slice::<Seg>() }.first().copied();
        match (seg, local.first().and_then(Option::as_ref)) {
            (Some(s), Some(l)) if s.id == l.id && s.with >= len as u64 => {
                copy(l.view as *mut u8);
                true
            }
            _ => false,
        }
    }

    pub fn load(&self, buf: &mut [u8]) {
        let len = buf.len();
        // SAFETY: `len` bytes are committed in the view.
        let done = self.counter(len, |v| unsafe {
            std::ptr::copy_nonoverlapping(v, buf.as_mut_ptr(), len)
        });
        if !done {
            self.read_at(0, buf);
        }
    }

    pub fn store(&self, data: &[u8]) -> Result<(), i64> {
        // SAFETY: as in `load`.
        let done = self.counter(data.len(), |v| unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), v, data.len())
        });
        if done {
            return Ok(());
        }
        self.write_at(0, data).map(drop)
    }

    /// Before a descriptor goes to the container of root `root`: that process holds the content
    /// too, which lasts even if the sender ends before it arrives.
    pub fn deliver_to(&self, root: u32) {
        if !common::in_bus(self.no()) {
            return;
        }
        self.with(|n, l| {
            if root != crate::tree::root() {
                n.crossed = 1;
            }
            for i in 0..n.segs.len() {
                // SAFETY: vector of Seg; `i` within it.
                let held = unsafe { n.segs.slice::<Seg>() }[i];
                if held.id == 0 || local(n, l, i).is_err() {
                    continue;
                }
                let sec = Arc::clone(&l[i].as_ref().expect("segment just opened").sec);
                // SAFETY: as above.
                let s = &mut unsafe { n.segs.slice::<Seg>() }[i];
                // SAFETY: vector of (pid, handle).
                let copies = unsafe { s.copies.slice::<(u32, u32)>() };
                if !copies.iter().any(|c| c.0 == root)
                    && let Some(h) = sec.delivery(root)
                {
                    common::sure(|| s.copies.push_of((root, h), |c| c.0));
                }
            }
        });
    }

    fn create(near: u64, mode: u32, step: u64) -> Result<Arc<RamNode>, i64> {
        let _t = common::lock_at(near);
        let no = common::allocate_of::<Node>(near).ok_or(-ENOMEM)?;
        let ino = new_id();
        // SAFETY: new block, zeroed (empty vectors).
        unsafe {
            let n = &mut *(no as *mut Node);
            n.known.ino = ino;
            n.attr = Attr::new(mode);
            n.step = step;
            // Only a memfd that asks accepts seals.
            n.seals = SEAL_SEAL;
        }
        if list(no).is_none() {
            common::release_of::<Node>(no);
            return Err(-ENOMEM);
        }
        Ok(RamNode::local(no, ino))
    }

    fn local(no: u64, ino: u64) -> Arc<RamNode> {
        enter(no, self_pid());
        let r = Arc::new(RamNode {
            no: AtomicU64::new(no),
            meta: Meta::from(ino, no + std::mem::offset_of!(Node, attr) as u64),
            local: Mutex::default(),
        });
        nodes().insert(no, Arc::downgrade(&r));
        r
    }

    /// The inode and the mode of the file at address `no`, which the namespace holds, without
    /// opening it. With the lock held.
    fn peek(no: u64) -> (u64, u32) {
        // SAFETY: the node is in the namespace.
        let n = unsafe { &*(follow(no) as *const Node) };
        (n.known.ino, n.attr.mode)
    }

    /// The `lstat` of the file at address `no`, which the namespace holds, without opening it. Not
    /// for the files of a server, which may have changed there.
    fn stat_of(no: u64) -> Stat {
        let (_t, _b, no) = locked_at(no);
        // SAFETY: the node is in the namespace.
        let n = unsafe { &*(no as *const Node) };
        let size = match n.attr.mode & S_IFMT {
            S_IFDIR => 4096,
            S_IFLNK => n.target.len() as u64,
            _ => n.len,
        };
        n.attr.stat(n.known.ino, size)
    }

    /// The file at address `no`, which the namespace holds. With the lock held.
    fn open(no: u64) -> Arc<RamNode> {
        let no = follow(no);
        // SAFETY: the node is in the namespace.
        let (ino, origin) = unsafe {
            let n = &*(no as *const Node);
            (n.known.ino, n.origin)
        };
        let mut map = nodes();
        let mut open = map.get(&no).and_then(Weak::upgrade);
        // Opened before it moved.
        if open.is_none()
            && origin != 0
            && let Some(old) = map.remove(&origin)
        {
            open = old.upgrade();
            map.insert(no, old);
        }
        drop(map);
        open.unwrap_or_else(|| RamNode::local(no, ino))
    }

    /// A descriptor on its way to another process (`SCM_RIGHTS`) keeps the file.
    pub fn in_flight(&self) -> u64 {
        let _t = self.locked();
        self.with(|n, _| common::sure(|| n.owners.push(0u32)));
        hold(self.no());
        self.no()
    }

    /// How many processes have the file open or mapped (`in_flight` does not count).
    pub fn owners_external(no: u64) -> usize {
        let (_t, _b, no) = locked_at(no);
        // SAFETY: the node lives while someone keeps it in flight.
        let owners = &unsafe { &*(no as *const Node) }.owners;
        // SAFETY: u32 vector.
        unsafe { owners.slice::<u32>() }
            .iter()
            .filter(|&&p| p != 0)
            .count()
    }

    /// Opens the file at address `no` without removing what keeps it (`in_flight`).
    pub fn safe(no: u64) -> Arc<RamNode> {
        let (_t, _b, no) = locked_at(no);
        enter(no, self_pid());
        RamNode::open(no)
    }

    /// Releases what `in_flight` held; the file disappears when nobody has it anymore.
    pub fn release_in_flight(no: u64) {
        let (_t, _b, no) = locked_at(no);
        // SAFETY: the node lives while someone keeps it in flight.
        let owners = &mut unsafe { &mut *(no as *mut Node) }.owners;
        // SAFETY: u32 vector.
        if let Some(i) = unsafe { owners.slice::<u32>() }
            .iter()
            .position(|&p| p == 0)
        {
            owners.remove::<u32>(i);
        }
        maybe_delete(no);
    }

    /// The address of the file, which other processes of the tree can open it by.
    pub fn number(&self) -> u64 {
        self.no()
    }

    /// Whether no other process, nor a descriptor in transit, holds the file.
    pub fn alone(&self) -> bool {
        self.with(|n, _| n.owners.len() <= 1)
    }

    /// Whether the file numbered `no`, of inode `ino`, is still held by a live process or a
    /// descriptor in transit.
    pub fn kept_open(no: u64, ino: u64) -> bool {
        let (_t, _b, no) = locked_at(no);
        // SAFETY: the nodes vector is of u64.
        if !unsafe { all(no).slice::<u64>() }.contains(&no) {
            return false;
        }
        // SAFETY: node from the list; its owners are u32.
        let node = unsafe { &*(no as *const Node) };
        if node.known.ino != ino {
            return false;
        }
        let pids = crate::tree::pids();
        // SAFETY: u32 vector.
        unsafe { node.owners.slice::<u32>() }
            .iter()
            .any(|&p| p == 0 || p == self_pid() || pids.contains(&p))
    }

    /// The file of a descriptor that arrived.
    pub fn receive(no: u64) -> Arc<RamNode> {
        // It may have moved since it was sent to a process of its own container.
        let (_t, _b, no) = locked_at(no);
        enter(no, self_pid());
        let r = RamNode::open(no);
        // SAFETY: the node lives while the descriptor in transit is listed among the owners.
        let owners = &mut unsafe { &mut *(no as *mut Node) }.owners;
        // SAFETY: u32 vector.
        if let Some(i) = unsafe { owners.slice::<u32>() }
            .iter()
            .position(|&p| p == 0)
        {
            owners.remove::<u32>(i);
        }
        // Whoever made the content may end: this process takes its own hold of it.
        if common::in_bus(no) {
            // SAFETY: as above; vector of Seg.
            for s in unsafe { (*(no as *mut Node)).segs.slice::<Seg>() } {
                if s.id != 0 {
                    own_copy(&mut s.copies);
                }
            }
        }
        r
    }

    /// Runs `f` with the node and this process's segments, under the tree lock.
    fn with<R>(&self, f: impl FnOnce(&mut Node, &mut Vec<Option<Local>>) -> R) -> R {
        let (_t, _b, no) = self.locked();
        let mut local = self.local.lock().expect("RAM file mutex poisoned");
        // SAFETY: the node lives while this process is listed among the owners.
        f(unsafe { &mut *(no as *mut Node) }, &mut local)
    }

    /// One more or one less name (the namespace). With the lock held.
    fn name(&self, more: bool) {
        self.with(|n, _| {
            if more {
                common::add_growth(self.no(), n.len);
            }
            n.names = if more { n.names + 1 } else { n.names - 1 };
        });
    }

    /// Target of the symbolic link.
    pub fn target(&self) -> String {
        // SAFETY: the target vector is of bytes.
        self.with(|n, _| String::from_utf8_lossy(unsafe { n.target.slice::<u8>() }).into_owned())
    }

    pub fn define_target(&self, target: &str) -> Result<(), i64> {
        self.with(|n, _| {
            n.target.room::<u8>(target.len())?;
            target.bytes().try_for_each(|b| n.target.push(b))
        })
        .ok_or(-ENOMEM)
    }

    pub fn seals(&self) -> u32 {
        self.with(|n, _| n.seals & !MARKS)
    }

    pub fn define_seals(&self, seals: u32) {
        self.with(|n, _| n.seals = seals | n.seals & MARKS);
    }

    /// Whether the file was born without a name (`O_TMPFILE`) and may still be given one.
    pub fn unnamed(&self) -> bool {
        self.with(|n, _| n.seals & UNNAMED != 0)
    }

    pub fn define_unnamed(&self, unnamed: bool) {
        self.with(|n, _| n.seals = n.seals & !UNNAMED | if unnamed { UNNAMED } else { 0 });
    }

    /// Says whether the file would be on a disk on Linux (the container's root, a volume), where
    /// its pages are cache: they go out under pressure and no process is killed for them. Those of
    /// a `tmpfs` or a memfd are memory of the container. Said before there is anything in it.
    pub fn define_cached(&self, cached: bool) {
        self.with(|n, _| n.seals = n.seals & !CACHED | if cached { CACHED } else { 0 });
    }

    pub fn cached(&self) -> bool {
        self.with(|n, _| n.is_cache())
    }

    /// Do the seals forbid mapping the file as shared and writable?
    pub fn sealed_for_write(&self) -> bool {
        self.seals() & (SEAL_WRITE | SEAL_WRITE_FUTURE) != 0
    }

    /// The server's file this is, or 0.
    pub fn remote(&self) -> u64 {
        // SAFETY: a live node; the field is set before the file has a name.
        unsafe { (*(self.no() as *const Node)).remote }
    }

    pub fn define_remote(&self, file: u64) {
        self.with(|n, _| n.remote = file);
    }

    /// The node this process has for the server's file `file`.
    pub fn of_remote(file: u64) -> Option<Arc<RamNode>> {
        let _t = common::lock();
        let open: Vec<Arc<RamNode>> = nodes().values().filter_map(Weak::upgrade).collect();
        open.into_iter().find(|n| n.remote() == file)
    }

    /// The same number in every process that maps the file.
    pub fn address(&self) -> u64 {
        self.no()
    }

    /// Whether someone still has this file open or mapped, besides the one asking.
    pub fn held(self: &Arc<Self>) -> bool {
        let (_t, _b, no) = self.locked();
        // SAFETY: a live node; the owners vector is of u32.
        let owners = unsafe { &*(no as *const Node) }.owners;
        // SAFETY: same.
        let others = unsafe { owners.slice::<u32>() }
            .iter()
            .any(|&p| p != self_pid() && crate::tree::alive(p));
        others || Arc::strong_count(self) > 1
    }

    /// The server's size and content mark; whether the content changed since the last look.
    pub fn remote_learned(&self, size: u64, change: u64) -> bool {
        self.with(|n, _| {
            n.len = size;
            let changed = n.change != 0 && n.change != change;
            n.change = change;
            changed
        })
    }

    /// A write reached `end` on the server.
    pub fn remote_grown(&self, end: u64) {
        self.with(|n, _| n.len = n.len.max(end));
    }

    /// The size last seen, without asking a server.
    pub fn local_size(&self) -> u64 {
        self.with(|n, _| n.len)
    }

    /// File size in bytes.
    pub fn size(self: &Arc<Self>) -> u64 {
        if self.remote() != 0 {
            crate::nfs::client::revalidate(self);
        }
        self.local_size()
    }

    /// Copies up to `buf.len()` bytes from `off`, limited to the file size.
    pub fn read_checked(&self, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
        match self.remote() {
            0 => Ok(self.read_local(off, buf)),
            _ => crate::nfs::client::read(self, off, buf),
        }
    }

    /// The same, for a caller to whom a failure is the end of the file.
    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> usize {
        self.read_checked(off, buf).unwrap_or(0)
    }

    /// Opens the segment with `off`, if this process has not, and makes it if it is a hole and the
    /// file is to be written (`writes`). To be called before the lock of the tree is taken, also by
    /// the position of a descriptor: taking or making a section and mapping it is what costs most
    /// in a file, and all the processes of the container would wait for it. Whatever fails here is
    /// tried again, and answered for, by who needs the segment.
    pub fn prepare(&self, off: u64, writes: bool) {
        // SAFETY: a live node; only a hint, and `step` never changes.
        let (image, step) = unsafe {
            let n = self.no() as *const Node;
            ((&raw const (*n).image).read_volatile(), (*n).step)
        };
        let i = (off / step) as usize;
        let open = |l: &Vec<Option<Local>>| matches!(l.get(i), Some(Some(_)));
        if image != 0 || open(&self.local.lock().expect("RAM file mutex poisoned")) {
            return;
        }
        let asked = self.with(|n, _| {
            if n.image != 0 || n.remote != 0 || !lazy(n.segs.home()) {
                return None;
            }
            // SAFETY: vector of Seg.
            let s = unsafe { n.segs.slice::<Seg>() }.get(i).copied();
            let cached = n.is_cache();
            let Some(s) = s.filter(|s| s.id != 0) else {
                // Only the first one, and with nobody else to give it to.
                let holders = common::holders(n.segs.home());
                let make = writes && i == 0 && holders.len() == 1;
                return make.then_some((0, (holders[0], 0), cached));
            };
            // SAFETY: vector of (pid, handle).
            let held = unsafe { s.copies.slice::<(u32, u32)>() }.first().copied()?;
            Some((s.id, held, cached))
        });
        let Some((id, (pid, h), cached)) = asked else {
            return;
        };
        let sec = match id {
            0 => section::create_reserve(step).ok(),
            _ => section::take_from(pid, h).map(Section::owned),
        };
        let Some(sec) = sec else { return };
        let Ok(view) = view_of(&sec, step, cached) else {
            return;
        };
        let mut new = Some(Local {
            id: if id == 0 { new_id() } else { id },
            sec: Arc::new(sec),
            view,
        });
        if id == 0 {
            let made = new.as_ref().expect("made above");
            let Some(h) = made.sec.keep_in(pid) else {
                return;
            };
            if self
                .with(|n, l| Self::fill(n, l, (pid, h), &mut new))
                .is_none()
            {
                section::close_in(pid, h);
            }
            return;
        }
        // The handle was of this section all along if the file still has it: no segment ever gets
        // the number of another.
        self.with(|n, l| {
            // SAFETY: vector of Seg.
            if unsafe { n.segs.slice::<Seg>() }.get(i).map(|s| s.id) != Some(id) {
                return;
            }
            if l.len() <= i {
                l.resize_with(i + 1, || None);
            }
            if l[i].as_ref().is_none_or(|x| x.id != id) {
                std::mem::swap(&mut l[i], &mut new);
            }
        });
    }

    /// Puts the segment `new`, which `held` keeps, in the first place of the file if that is still
    /// a hole.
    fn fill(
        n: &mut Node,
        l: &mut Vec<Option<Local>>,
        held: (u32, u32),
        new: &mut Option<Local>,
    ) -> Option<()> {
        if n.image != 0 || !lazy(n.segs.home()) {
            return None;
        }
        Self::reach(n, 0).ok()?;
        // SAFETY: vector of Seg, with one at least.
        let s = &mut unsafe { n.segs.slice::<Seg>() }[0];
        if s.id != 0 || common::holders(s.copies.home()) != [held.0] {
            return None;
        }
        s.copies.push(held)?;
        s.id = new.as_ref()?.id;
        if l.is_empty() {
            l.push(None);
        }
        std::mem::swap(&mut l[0], new);
        Some(())
    }

    /// What is in this memory, which for a server's file is what was brought for its mappings.
    pub fn read_local(&self, off: u64, buf: &mut [u8]) -> usize {
        self.prepare(off, false);
        self.with(|no, l| {
            if off >= no.len {
                return 0;
            }
            let n = buf.len().min((no.len - off) as usize);
            if no.image != 0 {
                // SAFETY: [off, off+n) is inside the image's bytes of this file (`set_image`).
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        (no.image + off) as *const u8,
                        buf.as_mut_ptr(),
                        n,
                    )
                };
                // A whole segment copied elsewhere (the code of a program): the image's pages
                // leave the working set, as clean file pages that Linux would not count.
                if n >= 64 << 10 {
                    // SAFETY: unlocking what is not locked changes no content.
                    unsafe {
                        windows_sys::Win32::System::Memory::VirtualUnlock(
                            (no.image + off) as *const _,
                            n,
                        )
                    };
                }
                return n;
            }
            let mut done = 0usize;
            for (i, inside, take) in pieces(no.step, off, n as u64) {
                let out = &mut buf[done..done + take as usize];
                done += take as usize;
                let mut copy = 0usize;
                // SAFETY: vector of Seg.
                let s = unsafe { no.segs.slice::<Seg>() }.get(i).copied();
                if let Some(s) = s.filter(|s| s.id != 0)
                    && let Ok(v) = local(no, l, i).map(|x| x.view)
                {
                    // Only the committed part is read; the rest is zero.
                    copy = s.with.saturating_sub(inside).min(take) as usize;
                    // SAFETY: [inside, inside+copy) is committed in the segment's view.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            (v + inside) as *const u8,
                            out.as_mut_ptr(),
                            copy,
                        );
                    }
                }
                out[copy..].fill(0);
            }
            n
        })
    }

    /// Ensures the index reaches position `i`.
    fn reach(n: &mut Node, i: u64) -> Result<(), i64> {
        if i >= MAX_SEGMENTS {
            return Err(-ENOMEM);
        }
        while n.segs.len() <= i as usize {
            n.segs.push(Seg::HOLE).ok_or(-ENOMEM)?;
        }
        Ok(())
    }

    /// Writes `data` at `off`, extending the file if needed (the hole is left with zeros).
    pub fn write_at(&self, off: u64, data: &[u8]) -> Result<usize, i64> {
        let end = off.checked_add(data.len() as u64).ok_or(-ENOMEM)?;
        if self.remote() != 0 {
            return crate::nfs::client::write(self, off, data);
        }
        self.meta.touched();
        self.prepare(off, true);
        self.with(|n, l| {
            if n.seals & (SEAL_WRITE | SEAL_WRITE_FUTURE) != 0
                || end > n.len && n.seals & SEAL_GROW != 0
            {
                return Err(-EPERM);
            }
            Self::own(n, l)?;
            Self::put(n, l, off, data)
        })
    }

    /// Writes at the end, wherever other processes left it by then; returns where that was.
    pub fn append(self: &Arc<Self>, data: &[u8]) -> Result<(u64, usize), i64> {
        // Only the holder of the lock changes the size. A server is not asked with it held.
        let _t = (self.remote() == 0).then(|| self.locked());
        let at = self.size();
        Ok((at, self.write_at(at, data)?))
    }

    /// Keeps in this memory what a server has at `off`, without telling it.
    pub fn store_local(&self, off: u64, data: &[u8]) -> Result<(), i64> {
        self.with(|n, l| Self::put(n, l, off, data).map(drop))
    }

    /// Where the content is in the mapped image, `(address, bytes)`, while nothing changed it.
    pub fn image_bytes(&self) -> Option<(u64, u64)> {
        self.with(|n, _| (n.image != 0).then_some((n.image, n.len)))
    }

    /// Makes the image's bytes the content of this new file, without copying them.
    pub fn set_image(&self, data: &'static [u8]) {
        if !data.is_empty() {
            self.with(|n, _| {
                n.image = data.as_ptr() as u64;
                n.len = data.len() as u64;
                common::add_growth(self.no(), n.len);
            });
        }
    }

    /// Leaves the content only in the file's own memory, to be changed.
    fn own(n: &mut Node, l: &mut Vec<Option<Local>>) -> Result<(), i64> {
        Self::copy(n, l)?;
        n.image = 0;
        n.seals &= !COPIED;
        Ok(())
    }

    /// Copies the content still in the image into the file's own memory, to map it.
    fn copy(n: &mut Node, l: &mut Vec<Option<Local>>) -> Result<(), i64> {
        if n.image == 0 || n.seals & COPIED != 0 {
            return Ok(());
        }
        // SAFETY: `set_image` got a slice of this length that lasts as long as the process.
        let data = unsafe { std::slice::from_raw_parts(n.image as *const u8, n.len as usize) };
        Self::put(n, l, 0, data)?;
        // The image's pages are no longer needed: unlocking what is not locked takes them out
        // of the working set, so the bytes are not counted twice.
        // SAFETY: a range of the read-only mapping; the call changes nothing in it.
        unsafe {
            windows_sys::Win32::System::Memory::VirtualUnlock(data.as_ptr().cast(), data.len())
        };
        n.seals |= COPIED;
        Ok(())
    }

    /// The write itself, with the lock held.
    fn put(n: &mut Node, l: &mut Vec<Option<Local>>, off: u64, data: &[u8]) -> Result<usize, i64> {
        let end = off.checked_add(data.len() as u64).ok_or(-ENOMEM)?;
        if !data.is_empty() {
            Self::reach(n, (end - 1) / n.step)?;
            // All memory is obtained before writing: failure does not leave a half-done write.
            for (i, inside, take) in pieces(n.step, off, data.len() as u64) {
                create_seg(n, i)?;
                // Commit in multiples of 64 KB (fewer calls); at the exact page when
                // mapped or at the start of the segment, so a small file is not charged 64 KB.
                let mapped = Arc::strong_count(&local(n, l, i)?.sec) > 1;
                let small = inside + take <= GRAN;
                let grain = if small || mapped { PAGE } else { GRAN };
                commit(n, l, i, (inside + take).next_multiple_of(grain).min(n.step))?;
            }
        }
        let mut done = 0usize;
        for (i, inside, take) in pieces(n.step, off, data.len() as u64) {
            let src = &data[done..done + take as usize];
            done += take as usize;
            let v = local(n, l, i)?.view;
            // SAFETY: [inside, inside+take) was committed above in the segment's view. `src`
            // may be a mapping of the file itself, hence `copy`.
            unsafe {
                std::ptr::copy(src.as_ptr(), (v + inside) as *mut u8, src.len());
            }
            n.gain(i, inside, inside + take);
        }
        common::add_growth(n.segs.home(), end.saturating_sub(n.len));
        n.len = n.len.max(end);
        Ok(data.len())
    }

    /// Sets the size: shrinks (returning the cut memory) or extends with zeros. As on
    /// Linux, what lies beyond the end ceases to exist even for whoever has the file mapped.
    pub fn set_len(self: &Arc<Self>, new_len: u64) -> Result<(), i64> {
        if self.remote() != 0 {
            let none = (None, None);
            return crate::nfs::client::set(self, None, none, Some(new_len), (None, None));
        }
        self.meta.touched();
        self.with(|n, l| {
            if new_len < n.len && n.seals & SEAL_SHRINK != 0
                || new_len > n.len && n.seals & SEAL_GROW != 0
            {
                return Err(-EPERM);
            }
            if new_len == 0 {
                n.image = 0;
                n.seals &= !COPIED;
            } else if new_len != n.len {
                Self::own(n, l)?;
            }
            if new_len < n.len {
                let _cut = Cut;
                for i in (new_len / n.step) as usize..n.segs.len() {
                    // SAFETY: vector of Seg.
                    if unsafe { n.segs.slice::<Seg>() }[i].id == 0 {
                        continue;
                    }
                    let begin = i as u64 * n.step;
                    if begin >= new_len && !shared(n) {
                        n.lose(i, 0, n.step);
                        // SAFETY: same.
                        release_seg(&mut unsafe { n.segs.slice::<Seg>() }[i]);
                        if let Some(x) = l.get_mut(i) {
                            *x = None;
                        }
                    } else {
                        cut_segment(n, l, i, new_len.saturating_sub(begin))?;
                    }
                }
                // SAFETY: same.
                while unsafe { n.segs.slice::<Seg>() }
                    .last()
                    .is_some_and(|s| s.id == 0)
                {
                    n.segs.remove::<Seg>(n.segs.len() - 1);
                }
            }
            common::add_growth(self.no(), new_len.saturating_sub(n.len));
            n.len = new_len;
            Ok(())
        })
    }

    /// `fallocate(PUNCH_HOLE)`: zeroes [off, off+n) without changing the size and returns the memory.
    pub fn punch(&self, off: u64, n: u64) -> Result<(), i64> {
        if self.remote() != 0 {
            return Err(-crate::sys::errno::EOPNOTSUPP);
        }
        self.meta.touched();
        self.with(|no, l| {
            Self::own(no, l)?;
            let len = no.len;
            let end = off.saturating_add(n).min(len);
            if off >= end {
                return Ok(());
            }
            let _cut = Cut;
            for i in (off / no.step) as usize..no.segs.len() {
                let begin = i as u64 * no.step;
                if begin >= end {
                    break;
                }
                // SAFETY: vector of Seg.
                let s = unsafe { no.segs.slice::<Seg>() }[i];
                if s.id == 0 {
                    continue;
                }
                if off <= begin && end >= (begin + no.step).min(len) && !shared(no) {
                    no.lose(i, 0, no.step);
                    // SAFETY: same.
                    release_seg(&mut unsafe { no.segs.slice::<Seg>() }[i]);
                    if let Some(x) = l.get_mut(i) {
                        *x = None;
                    }
                    continue;
                }
                zero(no, l, i, off.saturating_sub(begin), end - begin)?;
            }
            Ok(())
        })
    }

    /// Section and offset that show the file from `off` (a page multiple), and how many
    /// bytes of address follow in it. `None`: beyond the end of the file. `writes`: what is written
    /// there goes to the file. Otherwise the image goes on being its content, which costs far less
    /// to read than a segment that has to be opened.
    pub fn span(
        self: &Arc<Self>,
        off: u64,
        writes: bool,
    ) -> Result<Option<(Arc<Section>, u64, u64)>, i64> {
        if self.remote() != 0 {
            // The pages of the rest of this segment come from the server.
            let step = self.with(|n, _| n.step);
            let end = self.local_size().min((off / step + 1) * step);
            if off < end {
                crate::nfs::client::fill(self, off / PAGE * PAGE, end)?;
            }
        }
        self.with(|n, l| {
            if off >= n.len {
                return Ok(None);
            }
            if writes {
                Self::own(n, l)?;
            } else {
                Self::copy(n, l)?;
            }
            let (i, inside) = (off / n.step, off % n.step);
            Self::reach(n, i)?;
            let used = (n.len - i * n.step).min(n.step).next_multiple_of(PAGE);
            let i = i as usize;
            create_seg(n, i)?;
            commit(n, l, i, used)?;
            Ok(Some((
                Arc::clone(&local(n, l, i)?.sec),
                inside,
                used - inside,
            )))
        })
    }

    /// Does a view of `len` bytes at `off` over `sec` still show this file?
    pub fn show(&self, off: u64, len: u64, sec: &Arc<Section>) -> bool {
        self.with(|n, l| {
            let i = (off / n.step) as usize;
            // SAFETY: vector of Seg.
            let current = unsafe { n.segs.slice::<Seg>() }.get(i).map_or(0, |s| s.id);
            off + len <= n.len.next_multiple_of(PAGE)
                && matches!(l.get(i), Some(Some(x)) if x.id == current && Arc::ptr_eq(&x.sec, sec))
        })
    }
}

impl Drop for RamNode {
    fn drop(&mut self) {
        let (_t, _b, no) = self.locked();
        let was = self.no.load(Ordering::Relaxed);
        let mut map = nodes();
        // Another `RamNode` of the same file may have been born while this one waited for the lock,
        // and died too: the file is let go of once, by the last one that was born.
        let Some(mine) = [no, was]
            .into_iter()
            .find(|k| map.get(k).is_some_and(|w| std::ptr::eq(w.as_ptr(), self)))
        else {
            return;
        };
        map.remove(&mine);
        drop(map);
        // SAFETY: live node: this process is still listed among the owners.
        leave(&mut unsafe { &mut *(no as *mut Node) }.owners, |p| {
            p != self_pid()
        });
        maybe_delete(no);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process killed between any two writes to the lists of files leaves them so that the
    /// next one can use them.
    #[test]
    fn half_changed_lists_are_mended() {
        let _t = common::lock();
        let files: Vec<_> = (0..4).map(|_| RamNode::new().expect("file")).collect();
        let no: Vec<u64> = files.iter().map(|f| f.no()).collect();
        // SAFETY: live nodes, with the lock held; the vectors are of u64.
        let node = |no: u64| unsafe { &mut *(no as *mut Node) };
        let right = || {
            for (list, held) in [(&lists(0).nodes, false), (&lists(0).held, true)] {
                // SAFETY: as above.
                for (i, &no) in unsafe { list.slice::<u64>() }.iter().enumerate() {
                    let n = node(no);
                    let place = if held {
                        n.held as usize - 1
                    } else {
                        n.listed as usize
                    };
                    assert_eq!(place, i);
                }
            }
        };
        let count = lists(0).nodes.len();
        // Moved, but its place not written.
        node(no[3]).held += 1;
        node(no[2]).listed += 1;
        mend(0);
        right();
        // Copied to the place of another, but still in its own.
        let (all, held) = (&lists(0).nodes, &lists(0).held);
        let (i, k) = (node(no[1]).listed as usize, node(no[0]).held as usize - 1);
        // SAFETY: as above.
        unsafe {
            all.slice::<u64>()[i] = all.slice::<u64>()[all.len() - 1];
            held.slice::<u64>()[k] = held.slice::<u64>()[held.len() - 1];
        }
        mend(0);
        right();
        assert_eq!(lists(0).nodes.len(), count - 1);
        // In the list, but not told so; and out of it, but still told so.
        node(no[0]).held = 0;
        lists(0).held.push(no[0]).expect("room");
        mend(0);
        right();
        // The one taken out on purpose goes back, to be deleted as the others.
        list(no[1]).expect("room");
        mend(0);
        right();
        drop(files);
        right();
    }
    use crate::mm::{self, PROT_READ};
    use crate::section;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_NOACCESS, PAGE_READONLY};

    /// Steps used in the tests: the smallest possible (many seams), a medium one and the default.
    const STEPS: [u64; 3] = [GRAN, 3 * GRAN, STEP_DEFAULT];

    fn default(n: usize, seed: u8) -> Vec<u8> {
        (0..n)
            .map(|i| (i % 251) as u8 ^ seed.wrapping_add((i >> 12) as u8))
            .collect()
    }

    fn read(n: &RamNode, off: u64, len: usize) -> Vec<u8> {
        let mut v = vec![0xEE; len];
        let read = n.read_at(off, &mut v);
        v.truncate(read);
        v
    }

    /// # Safety
    /// [addr, addr+len) must be mapped and readable while the slice is used.
    unsafe fn mem<'a>(addr: u64, len: usize) -> &'a mut [u8] {
        mm::touch(addr, len);
        // SAFETY: guaranteed by the caller.
        unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, len) }
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        mm::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The page at `addr` exists (access allowed) or would fault.
    fn accessible(addr: u64) -> bool {
        mm::follow();
        let mut ok = false;
        section::regions(addr, PAGE, |_, _, info| {
            ok = info.State == MEM_COMMIT && info.Protect != PAGE_NOACCESS;
            Ok(())
        })
        .expect("VirtualQuery");
        ok
    }

    #[test]
    fn whole_page_beyond_the_end_is_not_accessible() {
        let _t = lock();
        for step in STEPS {
            let n = RamNode::with_step(step);
            // Large write: the loader commits in 64 KB grains, beyond the end.
            let data = default(68 << 10, 5);
            n.write_at(0, &data).unwrap();
            let m = mm::map_in(&n, 0, 1 << 20);
            let check = |size: u64| {
                let end = size.next_multiple_of(PAGE);
                assert!(accessible(m + end - PAGE), "step={step} size={size}");
                assert!(!accessible(m + end), "step={step} size={size}");
            };
            check(68 << 10);
            // Small cut inside the same segment.
            n.set_len((60 << 10) + 1).unwrap();
            mm::follow();
            check((60 << 10) + 1);
            assert_eq!(read(&n, 0, (60 << 10) + 1), &data[..(60 << 10) + 1]);
            // mprotect does not create pages beyond the end, and applies to those that appear later.
            assert_eq!(mm::mprotect(m, 1 << 20, PROT_READ), 0);
            check((60 << 10) + 1);
            n.set_len(80 << 10).unwrap();
            mm::follow();
            check(80 << 10);
            let mut protection = 0;
            section::regions(m + (72 << 10), PAGE, |_, _, info| {
                protection = info.Protect;
                Ok(())
            })
            .unwrap();
            assert_eq!(protection, PAGE_READONLY, "step={step}");
        }
    }

    #[test]
    fn step_accepts_units_and_rounds() {
        assert_eq!(read_step("mb:8"), Some(8 << 20));
        assert_eq!(read_step("gb:1"), Some(1 << 30));
        assert_eq!(read_step("kb:1"), Some(GRAN));
        for bad in ["", "8", "mb:0", "mb:x", "tb:1", "gb:999999999"] {
            assert_eq!(read_step(bad), None, "{bad}");
        }
    }

    #[test]
    fn write_crosses_segments_and_hole_reads_zeros() {
        for step in STEPS {
            let n = RamNode::with_step(step);
            let data = default(500 << 10, 7);
            assert_eq!(n.write_at(300 << 10, &data), Ok(data.len()));
            assert_eq!(n.size(), (300 << 10) + data.len() as u64);
            assert_eq!(read(&n, 300 << 10, data.len()), data, "step={step}");
            assert!(read(&n, 0, 300 << 10).iter().all(|&b| b == 0));
            assert!(read(&n, n.size(), 10).is_empty());
        }
    }

    #[test]
    fn set_len_shrinks_zeroing_and_extends_with_zeros() {
        for step in STEPS {
            let n = RamNode::with_step(step);
            n.write_at(0, &default(500 << 10, 3)).unwrap();
            n.set_len(70_000).unwrap();
            mm::follow();
            n.set_len(500 << 10).unwrap();
            mm::follow();
            assert_eq!(read(&n, 0, 70_000), default(70_000, 3));
            let rest = read(&n, 70_000, (500 << 10) - 70_000);
            assert!(rest.iter().all(|&b| b == 0), "step={step}");
        }
    }

    #[test]
    fn growing_does_not_move_or_recreate_what_exists() {
        let n = RamNode::with_step(GRAN);
        n.write_at(0, &[1u8; 4]).unwrap();
        let before = n.with(|no, l| local(no, l, 0).map(|x| x.view));
        for i in 1..200u64 {
            n.write_at(i * GRAN, &[2u8; 4]).unwrap();
        }
        assert_eq!(n.with(|no, l| local(no, l, 0).map(|x| x.view)), before);
        assert_eq!(n.with(|no, _| no.segs.len()), 200);
    }

    #[test]
    fn continuous_map_follows_file_growth() {
        let _t = lock();
        for step in STEPS {
            let n = RamNode::with_step(step);
            n.write_at(0, &default(1000, 1)).unwrap();
            // 1 MB range over a 1000-byte file.
            let m = mm::map_in(&n, 0, 1 << 20);
            // SAFETY: page 0 is inside the file, hence committed.
            assert_eq!(unsafe { mem(m, 1000) }, default(1000, 1));
            // Grows by write: the same pointer sees the new data.
            let new = default(700 << 10, 9);
            n.write_at(1000, &new).unwrap();
            // SAFETY: [0, file size) is committed in the mapped segments.
            let range = unsafe { mem(m, 1000 + new.len()) };
            assert_eq!(&range[1000..], &new[..], "step={step}");
            // A write through the pointer shows up in read.
            range[600 << 10] = 0x5A;
            assert_eq!(read(&n, 600 << 10, 1), [0x5A]);
            // Grows by ftruncate: the new area is accessible, zeroed and writable.
            n.set_len(1 << 20).unwrap();
            mm::follow();
            // SAFETY: the file now has the size of the mapped range.
            let everything = unsafe { mem(m, 1 << 20) };
            assert!(everything[1000 + new.len()..].iter().all(|&b| b == 0));
            everything[(1 << 20) - 1] = 7;
            assert_eq!(read(&n, (1 << 20) - 1, 1), [7]);
            // Shrinks and comes back: the same pointer sees zeros.
            n.set_len(10).unwrap();
            mm::follow();
            n.set_len(1 << 20).unwrap();
            mm::follow();
            // SAFETY: same range as before, still mapped.
            assert!(unsafe { mem(m, 1 << 20) }[10..].iter().all(|&b| b == 0));
            n.write_at(900 << 10, b"behind").unwrap();
            // SAFETY: same.
            assert_eq!(&unsafe { mem(m, 1 << 20) }[900 << 10..][..6], b"behind");
            assert_eq!(mm::munmap(m, 1 << 20), 0);
        }
    }

    #[test]
    fn map_with_offset_outside_64k() {
        let _t = lock();
        let n = RamNode::with_step(GRAN);
        let data = default(400 << 10, 4);
        n.write_at(0, &data).unwrap();
        let off = GRAN * 2 + PAGE;
        let m = mm::map_in(&n, off, 200 << 10);
        // SAFETY: range mapped and inside the file.
        let seen = unsafe { mem(m, 200 << 10) };
        assert_eq!(seen, &data[off as usize..][..200 << 10]);
        assert_eq!(m % PAGE, 0);
    }

    #[test]
    fn truncate_releases_mapped_segments_and_growing_restores_them() {
        let _t = lock();
        for step in STEPS {
            let n = RamNode::with_step(step);
            n.write_at(0, &default(300 << 10, 2)).unwrap();
            let m = mm::map_in(&n, 0, 1 << 20);
            n.set_len(0).unwrap();
            mm::follow();
            assert_eq!(
                n.with(|no, _| no.segs.len()),
                0,
                "nothing is left in the index"
            );
            assert!(!accessible(m), "nor in the map");
            n.write_at(0, &default(300 << 10, 8)).unwrap();
            // SAFETY: range mapped; the file went back to 300 KB.
            assert_eq!(unsafe { mem(m, 300 << 10) }, default(300 << 10, 8));
            // Cut in the middle of a segment: the start stays at the same pointer.
            n.set_len(5000).unwrap();
            mm::follow();
            // SAFETY: [0, 5000) is inside the file.
            assert_eq!(unsafe { mem(m, 5000) }, default(5000, 8));
            n.set_len(1 << 20).unwrap();
            mm::follow();
            // SAFETY: the file has the size of the mapped range.
            assert!(unsafe { mem(m, 1 << 20) }[5000..].iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn punch_zeroes_the_span_and_keeps_the_size() {
        let _t = lock();
        for step in STEPS {
            let n = RamNode::with_step(step);
            let data = default(700 << 10, 5);
            n.write_at(0, &data).unwrap();
            let m = mm::map_in(&n, 0, 700 << 10);
            n.punch(10_000, 500 << 10).unwrap();
            mm::follow();
            let mut expected = data.clone();
            expected[10_000..10_000 + (500 << 10)].fill(0);
            assert_eq!(n.size(), data.len() as u64);
            assert_eq!(read(&n, 0, data.len()), expected, "step={step}");
            // SAFETY: range mapped and inside the file.
            assert_eq!(unsafe { mem(m, 700 << 10) }, &expected[..]);
            assert_eq!(mm::munmap(m, 700 << 10), 0);
            n.punch(0, 700 << 10).unwrap();
            assert!(
                n.with(|no, _| unsafe { no.segs.slice::<Seg>() }.iter().all(|s| s.id == 0)),
                "without a map, everything is loose"
            );
        }
    }

    /// What a cgroup charges for a file in memory: the pages written, wherever they are, and not
    /// those that are only there to be mapped.
    #[test]
    fn what_was_written_is_counted() {
        let _t = lock();
        for step in STEPS {
            let n = RamNode::with_step(step);
            let known = || n.with(|no, _| no.known);
            n.set_len(4 << 20).unwrap();
            assert_eq!(known().written, 0, "step={step}");
            n.write_at(0, &default(5000, 1)).unwrap();
            assert_eq!(known().written, 2 * PAGE, "step={step}");
            n.write_at(0, &default(700 << 10, 1)).unwrap();
            assert_eq!(known().written, 700 << 10, "step={step}");
            // Again in the same place: nothing more.
            n.write_at(100 << 10, &default(200 << 10, 2)).unwrap();
            assert_eq!(known().written, 700 << 10, "step={step}");
            // SAFETY: the memory of this process, into what the caller owns.
            let read = |from: u64, to: *mut c_void, bytes: usize| unsafe {
                std::ptr::copy_nonoverlapping(from as *const u8, to.cast(), bytes);
                true
            };
            let all = written_in(n.address(), read);
            assert_eq!(all.iter().map(|w| w.1).sum::<u64>(), 700 << 10);
            assert!(all.iter().all(|w| w.0 + w.1 <= 700 << 10));
            let cuts = known().cuts;
            n.set_len(256 << 10).unwrap();
            assert_eq!(known().written, 256 << 10, "step={step}");
            assert!(known().cuts > cuts);
            n.set_len(0).unwrap();
            assert_eq!(known().written, 0, "step={step}");
        }
    }
}
