//! Guest memory. The arena is an NT *placeholder*, sliced into 4 KB pages: private memory
//! and file views sit side by side, at the same granularity as Linux. Windows' 64 KB
//! does not show through to the program.
//!
//! Two layers:
//! - **regions** (`vmas`): what the guest asked for (protection, name, anonymous or file);
//! - **views**: what NT has mapped. In a file mapping, whatever has no view is a
//!   *placeholder*: it is beyond the end of the file (on Linux, SIGBUS) or has not been mounted yet.
//!
//! A file that grows is resolved at the access fault (`missing`), including when whoever grew it was
//! another Windows process. A file that shrinks is resolved after the syscall (`follow`).
//! A private mapping is copy-on-write; pages already copied are preserved when the view
//! has to be rebuilt.
//!
//! Executable code is a copy in private memory, rewritten before becoming RX (W^X). An RWX region
//! alternates per page between RW and RX (`fault`).
//!
//! No page runs while it has the bytes of a `syscall` not proven to be one: executed as it is, it
//! would enter the Windows kernel with a Linux number. Such a page has a [`Gate`]: it is mapped
//! without execution, and the fault taken when something jumps there proves what runs. A page of
//! executable memory found without execution and without a gate is looked at then, so losing a
//! gate is always safe.
//!
//! Lock order: file table -> STATE -> temp FS node.

mod lock;
pub mod outside;
pub use lock::{locked_bytes, mlock, mlockall, munlock, munlockall};

use crate::files::{MapSrc, Opened, Source};
use crate::maps::{self, Behind};
use crate::ram::RamNode;
use crate::rewrite::{Points, arrive};
use crate::section::{self, Section};
use crate::sys::errno::{EACCES, EAGAIN, EEXIST, EFAULT, EINVAL, ENOMEM, ENXIO, EOPNOTSUPP, EPERM};
use crate::{breakpoints, files, rewrite, room, trace, veh};
use iced_x86::{Code, Decoder, DecoderOptions};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::ops::{Deref, DerefMut};
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use windows_sys::Win32::Foundation::{ERROR_USER_MAPPED_FILE, HANDLE};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_DECOMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOPY, VirtualAlloc, VirtualFree, VirtualQuery,
};

pub const PAGE: u64 = 4096;
/// Windows reservation alignment (only to ask the system for a new address).
const GRAN: u64 = 0x10000;
/// Address space reserved for the whole arena (no memory cost until commit).
const ARENA_SIZE: u64 = 8 << 30;
const HEAP_RESERVE: u64 = 256 << 20;

pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;
const MAP_SHARED: u64 = 0x01;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;
const MREMAP_MAYMOVE: u64 = 1;
const MREMAP_FIXED: u64 = 2;

/// The names of shared memory that is no file: anonymous, and the start of that of `shmat` (what
/// the kernel calls it; no path starts like that one).
const SHARED: &str = "[shared]";
const SYSV: &str = "/SYSV";

/// File behind a mapping.
enum Origin {
    Disk {
        f: Arc<Opened>,
        /// The section of a disk file has the size the file had when it was created.
        sec: Mutex<Option<(u64, Arc<Section>)>>,
        prot: u32,
    },
    Ram(Arc<RamNode>),
    /// A private mapping of a file of the image that nothing changed: views of the image file
    /// itself, so pages are read when touched and shared by every process that has them.
    Image {
        node: Arc<RamNode>,
        sec: Arc<Section>,
        /// Where the file starts in the section (a page boundary), and its size.
        at: u64,
        len: u64,
    },
    /// Stubs of patched code, which the processes of the container share.
    Stubs,
}

/// Piece that can be mapped from a file offset.
struct Span {
    sec: Arc<Section>,
    sec_off: u64,
    /// Bytes of address (whole pages).
    len: u64,
    /// Bytes of the section that the view shows (less than `len` on the last page of a disk file).
    visible: u64,
}

fn size(f: &File) -> u64 {
    f.metadata().map_or(0, |m| m.len())
}

impl Origin {
    /// What the file has at `off` (a page multiple), up to `max` bytes. `None`: beyond the end.
    /// `writes`: the program may write to the file there.
    fn span(&self, off: u64, max: u64, writes: bool) -> Result<Option<Span>, i64> {
        match self {
            Origin::Disk { f, sec, prot } => {
                let size = size(f);
                if off >= size {
                    return Ok(None);
                }
                let mut keep = sec.lock().expect("section mutex poisoned");
                let current = match &*keep {
                    Some((t, s)) if *t == size => Arc::clone(s),
                    _ => {
                        let h = f.as_raw_handle() as HANDLE;
                        let s = Arc::new(section::create_for_file(h, *prot)?);
                        *keep = Some((size, Arc::clone(&s)));
                        s
                    }
                };
                let visible = (size - off).min(max);
                Ok(Some(Span {
                    sec: current,
                    sec_off: off,
                    len: visible.next_multiple_of(PAGE),
                    visible,
                }))
            }
            Origin::Ram(node) => Ok(node.span(off, writes)?.map(|(sec, sec_off, n)| Span {
                sec,
                sec_off,
                len: n.min(max),
                visible: n.min(max),
            })),
            Origin::Image { sec, at, len, .. } => Ok((off < *len).then(|| {
                let visible = (*len - off).min(max);
                Span {
                    sec: Arc::clone(sec),
                    sec_off: at + off,
                    len: visible.next_multiple_of(PAGE),
                    visible,
                }
            })),
            // They belong to no mapping of the program.
            Origin::Stubs => Ok(None),
        }
    }
}

/// Section view mapped in the arena.
#[derive(Clone)]
struct View {
    len: u64,
    visible: u64,
    origin: Arc<Origin>,
    /// Offset in the file.
    off: u64,
    sec: Arc<Section>,
    sec_off: u64,
    private: bool,
}

impl View {
    /// The `len` bytes of the view from `from` on.
    fn part(&self, from: u64, len: u64) -> View {
        View {
            len,
            visible: (self.visible - from).min(len),
            off: self.off + from,
            sec_off: self.sec_off + from,
            ..self.clone()
        }
    }

    /// The view still shows the file as it is.
    fn holds(&self) -> bool {
        match &*self.origin {
            Origin::Disk { f, .. } => {
                let size = size(f);
                self.off + self.visible <= size
                    && (self.visible == self.len || self.off + self.visible == size)
            }
            Origin::Ram(node) => node.show(self.off, self.len, &self.sec),
            // Private, over a file that stays as it was.
            Origin::Image { .. } | Origin::Stubs => true,
        }
    }
}

/// Private copy of a file in anonymous memory (executable code and generated files).
#[derive(Clone)]
struct Copy {
    source: Arc<Source>,
    off: u64,
    /// Requested with `MAP_SHARED`: writing to it would not reach the file.
    shared: bool,
}

#[derive(Clone)]
struct Map {
    origin: Arc<Origin>,
    off: u64,
    shared: bool,
    /// The descriptor allowed writing (`mprotect` with write on a shared map).
    write: bool,
}

#[derive(Clone)]
enum Obj {
    Anon(Option<Copy>),
    /// Anonymous memory mapped without access: only reserved. A long stretch that opens to be
    /// written and run stays so, and each part is committed when first used (see `LAZY`).
    Closed,
    File(Map),
}

impl Obj {
    /// The same object, `n` bytes further on.
    fn ahead(&self, n: u64) -> Obj {
        let mut o = self.clone();
        match &mut o {
            Obj::Anon(Some(c)) => c.off += n,
            Obj::File(m) => m.off += n,
            Obj::Anon(None) | Obj::Closed => {}
        }
        o
    }

    /// Is `b` the continuation of this object, `n` bytes further on?
    fn follow(&self, b: &Obj, n: u64) -> bool {
        match (self, b) {
            (Obj::Anon(None), Obj::Anon(None)) | (Obj::Closed, Obj::Closed) => true,
            (Obj::Anon(Some(x)), Obj::Anon(Some(y))) => {
                Arc::ptr_eq(&x.source, &y.source) && y.off == x.off + n
            }
            (Obj::File(x), Obj::File(y)) => {
                Arc::ptr_eq(&x.origin, &y.origin) && x.shared == y.shared && y.off == x.off + n
            }
            _ => false,
        }
    }
}

/// Region visible to the guest (one line of /proc/self/maps).
#[derive(Clone)]
struct Vma {
    end: u64,
    prot: u64,
    /// The full path of a file, or `[anon]`, `[heap]`, `[stack]`...
    name: String,
    /// Where it starts in the file of a program copied when it was loaded.
    program: Option<u64>,
    obj: Obj,
    /// `VM_LOCKED` (see [`lock`]).
    locked: bool,
}

/// Where the arena goes for a program that asked for no random addresses (`ADDR_NO_RANDOMIZE`):
/// where Linux puts its image, which is also far from everything that Windows places.
const FIXED_ARENA: u64 = 0x5555_5555_0000;
/// The bytes below it are the stack's (see [`below_the_fixed`]).
pub fn below_the_fixed(len: usize) -> *const c_void {
    (FIXED_ARENA - len as u64) as *const c_void
}

struct State {
    /// The start of the arena that Windows chose the place of.
    home: u64,
    heap_base: u64,
    brk: u64,
    heap_committed: u64,
    vmas: BTreeMap<u64, Vma>,
    views: BTreeMap<u64, View>,
    /// Free addresses (placeholders), merged when adjacent.
    free: BTreeMap<u64, u64>,
    /// Ranges that are ours: the arena and what a `MAP_FIXED` asked for outside it.
    managed: Vec<(u64, u64)>,
    /// Those of them taken because the arena was full.
    grown: Vec<(u64, u64)>,
    /// Pages of private views that are already a copy.
    dirty: BTreeSet<u64>,
    /// `syscall`s patched when they were about to run. The byte there was 0x0F.
    jit: BTreeSet<u64>,
    /// Pages that do not run as they are.
    gates: BTreeMap<u64, Gate>,
    /// Pages with a gate that run in their place, by the time they were opened: the processor stops
    /// at what is suspect in them.
    stops: Vec<Open>,
    /// Something else in the machine uses those registers: no page is opened any more.
    no_stops: bool,
    /// What is left of the blocks taken for copies of code.
    room: Vec<(u64, u64)>,
    /// Where there was no room for one: near which page, and for how many bytes.
    full: Vec<(u64, u64)>,
    /// The copies made of the code of each page, start and length, and the ones of pages that are
    /// gone, to be used again.
    copied: BTreeMap<u64, Vec<(u64, u64)>>,
    spare: Vec<(u64, u64)>,
    /// How many times something arrived at each page with a gate, while tracing.
    arrivals: BTreeMap<u64, u64>,
    /// Loaded images the next execve may take over, as long as nothing here touches them.
    images: Vec<Watched>,
    /// `mlockall(MCL_FUTURE)`: new mappings are locked, and without `MCL_ONFAULT` populated.
    lock_future: bool,
    populate_future: bool,
}

/// A page with bytes of a `syscall` that may be one or not.
struct Gate {
    /// Where they are.
    suspects: Vec<u64>,
    /// The protection of the page once none is left.
    open: u32,
    /// Copies of what runs from the place of an arrival (see [`arrive`]).
    copies: BTreeMap<u64, u64>,
    /// How many arrivals there were since the page was last open, and how many times it was.
    arrivals: u32,
    opened: u32,
}

/// A page with a gate that runs in its place.
struct Open {
    page: u64,
    gate: Gate,
    /// Where an instruction that ends in one of its suspects may start.
    places: Vec<u64>,
}

impl Gate {
    fn new(suspects: Vec<u64>, open: u32) -> Gate {
        Gate {
            suspects,
            open,
            copies: BTreeMap::new(),
            arrivals: 0,
            opened: 0,
        }
    }

    /// Did so much arrive that the page should run in its place? Each time takes longer, as pages
    /// may compete for the registers.
    fn busy(&self) -> bool {
        const MANY: u32 = 64;
        self.arrivals >= MANY << self.opened.min(20)
    }

    fn closed(&self) -> u32 {
        if self.written() {
            PAGE_READWRITE
        } else {
            PAGE_READONLY
        }
    }

    /// Can the program write to the page without the loader knowing?
    fn written(&self) -> bool {
        self.open == PAGE_EXECUTE_READWRITE
    }
}

/// The address ranges of a loaded image (the first one names it) and, among them, the ones
/// that are data.
struct Watched {
    ranges: Vec<(u64, u64)>,
    writable: Vec<(u64, u64)>,
}

impl Watched {
    fn overlaps(&self, a: u64, b: u64) -> bool {
        self.ranges.iter().any(|&(x, y)| a < y && x < b)
    }

    /// Does `[a, b)` reach anything besides the image's data?
    fn code_overlaps(&self, a: u64, b: u64) -> bool {
        self.ranges.iter().any(|&(x, y)| {
            let (x, y) = (a.max(x), b.min(y));
            x < y && !less(x, y, &self.writable).is_empty()
        })
    }
}

/// Watches a loaded image: `reset` can keep it while no call of the program changes it.
pub fn watch(ranges: Vec<(u64, u64)>, writable: Vec<(u64, u64)>) {
    state(|st| st.images.push(Watched { ranges, writable }));
}

/// Private pages saved before undoing a view.
type Saved = Vec<(u64, Vec<u8>)>;

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// How many times the disk views were removed: whoever faulted during that repeats the access.
static UNMOUNTS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Last repeated access with nothing to mount: address and the `UNMOUNTS` of that time.
    static REPEATED: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    static WITH_LOCK: Cell<bool> = const { Cell::new(false) };
    /// Pages released for one instruction in `fault`: which, the protection for it and the one
    /// they have otherwise.
    static STEP: Cell<[(u64, u32, u32); 2]> = const { Cell::new([(0, 0, 0); 2]) };
    /// The other threads are suspended for it, and it is their turn after.
    static LONE: Cell<bool> = const { Cell::new(false) };
}

/// `STATE` held by this thread. Marks who has it, so `missing` and `touch` can tell the thread
/// itself (there is no way to wait) from another one (just wait).
struct Lock(MutexGuard<'static, Option<State>>);

impl Deref for Lock {
    type Target = Option<State>;
    fn deref(&self) -> &Option<State> {
        &self.0
    }
}

impl DerefMut for Lock {
    fn deref_mut(&mut self) -> &mut Option<State> {
        &mut self.0
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        WITH_LOCK.set(false);
    }
}

fn lock() -> Lock {
    held(STATE.lock().expect("memory mutex poisoned"))
}

fn held(g: MutexGuard<'static, Option<State>>) -> Lock {
    WITH_LOCK.set(true);
    Lock(g)
}

/// `None` when it is this very thread that holds the lock.
fn outside_lock() -> Option<Lock> {
    (!WITH_LOCK.get()).then(lock)
}

fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    f(lock().as_mut().expect("mm::init was not called"))
}

fn align_up(v: u64, a: u64) -> u64 {
    (v + a - 1) & !(a - 1)
}

/// Keys of `map` whose range [key, end(value)) crosses [a, b).
fn cross<V>(map: &BTreeMap<u64, V>, a: u64, b: u64, end: impl Fn(u64, &V) -> u64) -> Vec<u64> {
    let before = map
        .range(..a)
        .next_back()
        .filter(|(s, v)| end(**s, v) > a)
        .map(|(s, _)| *s);
    before
        .into_iter()
        .chain(map.range(a..b).map(|(s, _)| *s))
        .collect()
}

fn vmas_em(st: &State, a: u64, b: u64) -> Vec<u64> {
    cross(&st.vmas, a, b, |_, v| v.end)
}

fn views_em(st: &State, a: u64, b: u64) -> Vec<u64> {
    cross(&st.views, a, b, |s, v| s + v.len)
}

/// Parts of [a, b) outside `remove` (sorted ranges).
fn less(a: u64, b: u64, remove: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut output = Vec::new();
    let mut pos = a;
    for &(x, y) in remove {
        if x > pos {
            output.push((pos, x.min(b)));
        }
        pos = pos.max(y);
    }
    if pos < b {
        output.push((pos, b));
    }
    output.retain(|(x, y)| x < y);
    output
}

fn win_anon(prot: u64) -> u32 {
    match (
        prot & PROT_READ != 0,
        prot & PROT_WRITE != 0,
        prot & PROT_EXEC != 0,
    ) {
        (_, true, _) => PAGE_READWRITE,
        (_, false, true) => PAGE_EXECUTE_READ,
        (true, false, false) => PAGE_READONLY,
        (false, false, false) => PAGE_NOACCESS,
    }
}

fn win_view(prot: u64, private: bool) -> u32 {
    match win_anon(prot) {
        PAGE_READWRITE if private => PAGE_WRITECOPY,
        p => p,
    }
}

/// Records the pages of private views in [a, b) that NT already copied (they show up as RW).
fn note_dirty(st: &mut State, a: u64, b: u64) {
    for s in views_em(st, a, b) {
        let v = &st.views[&s];
        if !v.private {
            continue;
        }
        let (x, y) = (a.max(s), b.min(s + v.len));
        let dirty = &mut st.dirty;
        // Failing here would mean a nonexistent view, and it is registered.
        let _ = section::regions(x, y - x, |r, n, info| {
            if info.State == MEM_COMMIT
                && matches!(info.Protect, PAGE_READWRITE | PAGE_EXECUTE_READWRITE)
            {
                dirty.extend((r..r + n).step_by(PAGE as usize));
            }
            Ok(())
        });
    }
}

/// Content of the private pages of [a, b).
fn save(st: &mut State, a: u64, b: u64) -> Result<Saved, i64> {
    note_dirty(st, a, b);
    let mut saved = Saved::new();
    for &p in st.dirty.range(a..b) {
        section::protect(p, PAGE, PAGE_READONLY)?;
        // SAFETY: committed view page, now readable.
        saved.push((p, unsafe { crate::mem::slice(p, PAGE as usize) }.to_vec()));
    }
    Ok(saved)
}

/// Puts a private page back at `p`, if there is a view there (the one the cut took does not come back).
fn restore(st: &mut State, p: u64, data: &[u8]) -> Result<(), i64> {
    let Some((&s, v)) = st.views.range(..=p).next_back() else {
        return Ok(());
    };
    if s + v.len <= p || !v.private {
        return Ok(());
    }
    section::protect(p, PAGE, PAGE_WRITECOPY)?;
    // SAFETY: private copy-on-write view page.
    unsafe { crate::mem::slice_mut(p, PAGE as usize) }.copy_from_slice(data);
    st.dirty.insert(p);
    protect_views(st, p, p + PAGE)
}

/// Undoes the view that starts at `s`, leaving a placeholder; returns the private pages copied.
fn undo_view(st: &mut State, s: u64) -> Result<(View, Saved), i64> {
    let len = st.views[&s].len;
    let saved = save(st, s, s + len)?;
    for (p, _) in &saved {
        st.dirty.remove(p);
    }
    section::empty(s);
    Ok((st.views.remove(&s).expect("view registered"), saved))
}

/// Is what `m` would map over `[a, b)` already there, untouched? So it is when a program loader
/// maps a segment over its own mapping of the whole file: only the protection changes, and the view
/// can stay.
fn already_there(st: &mut State, a: u64, b: u64, m: &Map) -> bool {
    let Origin::Image { node, sec, .. } = &*m.origin else {
        return false;
    };
    let same = st.views.range(..=a).next_back().is_some_and(|(&s, v)| {
        s + v.len >= b
            && v.private
            && !m.shared
            && v.off + (a - s) == m.off
            // Not the patched pages.
            && Arc::ptr_eq(&v.sec, sec)
            && matches!(&*v.origin, Origin::Image { node: n, .. } if Arc::ptr_eq(n, node))
    });
    if !same || !points_in(st, a, b).is_empty() {
        return false;
    }
    note_dirty(st, a, b);
    st.dirty.range(a..b).next().is_none()
}

/// Applies the regions' protection to the views of [a, b).
fn protect_views(st: &State, a: u64, b: u64) -> Result<(), i64> {
    for s in views_em(st, a, b) {
        let v = &st.views[&s];
        let (x, y) = (a.max(s), b.min(s + v.len));
        for k in vmas_em(st, x, y) {
            let r = &st.vmas[&k];
            let (i, f) = (x.max(k), y.min(r.end));
            section::protect(i, f - i, win_view(r.prot, v.private))?;
        }
    }
    for (&p, gate) in st.gates.range(a..b) {
        if has_view(st, p) {
            section::protect(p, PAGE, gate.closed())?;
        }
    }
    Ok(())
}

/// Maps `v` at `addr`, which must be empty, and puts the private pages back.
fn mount_view(st: &mut State, addr: u64, v: View, saved: &Saved) -> Result<(), i64> {
    section::isolate(addr, v.len)?;
    let initial = if matches!(*v.origin, Origin::Image { .. }) {
        // Code is mapped from here too, and the view's first protection bounds the later ones.
        PAGE_EXECUTE_WRITECOPY
    } else if v.private {
        PAGE_WRITECOPY
    } else {
        match &*v.origin {
            Origin::Disk { prot, .. } => *prot,
            Origin::Ram(_) => PAGE_READWRITE,
            Origin::Image { .. } => PAGE_EXECUTE_WRITECOPY,
            Origin::Stubs => PAGE_EXECUTE_READ,
        }
    };
    section::fill(addr, &v.sec, v.sec_off, v.visible, initial)?;
    if let Origin::Ram(node) = &*v.origin
        && !v.private
    {
        let file = if node.cached() { 0 } else { node.address() };
        crate::charge::mapped(addr, v.len, file, v.off, (v.sec.handle(), v.sec_off));
    }
    let len = v.len;
    if matches!(*v.origin, Origin::Image { .. }) && v.visible < len {
        // What follows the file in its last page is the rest of the image: it reads as zeros.
        // SAFETY: inside the page just mapped copy-on-write, with no one else looking yet.
        unsafe { crate::mem::slice_mut(addr + v.visible, (len - v.visible) as usize) }.fill(0);
    }
    st.views.insert(addr, v);
    protect_views(st, addr, addr + len)?;
    for (p, data) in saved {
        if (addr..addr + len).contains(p) {
            restore(st, *p, data)?;
        }
    }
    Ok(())
}

/// If a view crosses `at`, splits it in two (NT undoes the whole view; the halves come back).
fn divide_view(st: &mut State, at: u64) -> Result<(), i64> {
    let Some((&s, _)) = st
        .views
        .range(..at)
        .next_back()
        .filter(|(s, v)| *s + v.len > at)
    else {
        return Ok(());
    };
    let (v, saved) = undo_view(st, s)?;
    let n = at - s;
    mount_view(st, s, v.part(0, n), &saved)?;
    mount_view(st, at, v.part(n, v.len - n), &saved)
}

fn divide_vma(st: &mut State, at: u64) {
    let Some((&s, _)) = st.vmas.range(..at).next_back().filter(|(_, v)| v.end > at) else {
        return;
    };
    let v = st.vmas.get_mut(&s).expect("region registered");
    let mut after = v.clone();
    v.end = at;
    after.obj = after.obj.ahead(at - s);
    after.program = after.program.map(|o| o + (at - s));
    st.vmas.insert(at, after);
}

/// Merges equal, adjacent anonymous regions, as Linux does.
fn join_vmas(st: &mut State, a: u64, b: u64) {
    let mut keys = vmas_em(st, a.saturating_sub(1), b.saturating_add(1)).into_iter();
    let Some(mut current) = keys.next() else {
        return;
    };
    for k in keys {
        let (x, y) = (&st.vmas[&current], &st.vmas[&k]);
        if x.end == k
            && x.prot == y.prot
            && x.name == y.name
            && x.locked == y.locked
            && x.obj.follow(&y.obj, k - current)
            && x.program.map(|o| o + (k - current)) == y.program
        {
            let end = y.end;
            st.vmas.remove(&k);
            st.vmas.get_mut(&current).expect("region registered").end = end;
        } else {
            current = k;
        }
    }
}

/// Registers a region (replaces what the registry had there, without touching memory).
fn register(st: &mut State, addr: u64, len: u64, prot: u64, name: &str, obj: Obj) {
    let end = addr + len;
    if rwx(prot) {
        RUNS.store(true, SeqCst);
    }
    divide_vma(st, addr);
    divide_vma(st, end);
    for s in vmas_em(st, addr, end) {
        st.vmas.remove(&s);
    }
    st.vmas.insert(
        addr,
        Vma {
            end,
            prot,
            name: name.to_string(),
            program: None,
            obj,
            locked: st.lock_future,
        },
    );
    join_vmas(st, addr, end);
}

fn occupy(st: &mut State, a: u64, b: u64) {
    for s in cross(&st.free, a, b, |_, f| *f) {
        let f = st.free.remove(&s).expect("free registered");
        if s < a {
            st.free.insert(s, a);
        }
        if f > b {
            st.free.insert(b, f);
        }
    }
}

fn release_range(st: &mut State, mut a: u64, mut b: u64) {
    if let Some((&s, &f)) = st.free.range(..=a).next_back()
        && f >= a
    {
        a = s;
        b = b.max(f);
    }
    while let Some((&s, &f)) = st.free.range(a..=b).next() {
        st.free.remove(&s);
        b = b.max(f);
    }
    st.free.insert(a, b);
    let reach = rewrite::REACH;
    (st.full).retain(|&(page, len)| b - a < len || b + reach < page || page + reach < a);
}

/// First free address, a multiple of `grain`, with `len` bytes from `from`. For a `view`, not
/// in a reservation that is partly in use (see `section::in_use`).
fn find(st: &State, len: u64, from: u64, grain: u64, view: bool) -> Option<u64> {
    // Unasked, only the arena: what is free below it was taken for a fixed address, and the next
    // program may be linked there.
    let from = if from == 0 { st.heap_base } else { from };
    st.free.iter().find_map(|(&begin, &end)| {
        let mut s = align_up(begin.max(from), grain);
        while end.saturating_sub(s) >= len {
            let used = view.then(|| section::in_use(s, len, begin, end));
            match used.flatten() {
                Some(top) => s = align_up(top, grain),
                None => return Some(s),
            }
        }
        None
    })
}

/// A free address for `len` bytes that the program did not ask for: in the arena or, once that is
/// full, in more address space taken from Windows. Only the address space of the machine limits
/// what a program maps on Linux (CUDA and its libraries go beyond the arena).
fn space(st: &mut State, len: u64, view: bool) -> Option<u64> {
    let found = find(st, len, 0, PAGE, view).or_else(|| {
        st.grown
            .iter()
            .find_map(|&(a, b)| find(st, len, a, PAGE, view).filter(|x| x + len <= b))
    });
    if found.is_some() {
        return found;
    }
    let least = len.checked_add(GRAN - 1)? & !(GRAN - 1);
    let (base, size) = [least.max(ARENA_SIZE), least]
        .into_iter()
        .find_map(|n| Some((section::reserve_placeholder(None, n).ok()?, n)))?;
    st.managed.push((base, base + size));
    st.grown.push((base, base + size));
    release_range(st, base, base + size);
    Some(base)
}

fn is_free(st: &State, a: u64, len: u64) -> bool {
    st.free
        .range(..=a)
        .next_back()
        .is_some_and(|(_, &f)| a.checked_add(len).is_some_and(|b| b <= f))
}

/// Takes over [a, b) entirely (`MAP_FIXED` outside the arena): reserves placeholders in the 64 KB
/// blocks that are missing.
fn ensure_managed(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    st.managed.sort_unstable();
    for (x, y) in less(a, b, &st.managed.clone()) {
        let (begin, end) = (x & !(GRAN - 1), align_up(y, GRAN));
        for (i, f) in less(begin, end, &st.managed.clone()) {
            section::reserve_placeholder(Some(i), f - i).map_err(|_| -ENOMEM)?;
            st.managed.push((i, f));
            st.managed.sort_unstable();
            release_range(st, i, f);
        }
    }
    Ok(())
}

/// Occupies [a, a+len), which is free, with a private reservation without commit.
fn allocate_anon(st: &mut State, a: u64, len: u64) -> Result<(), i64> {
    section::allocate_private(a, len)?;
    occupy(st, a, a + len);
    Ok(())
}

/// Removes everything in [a, b) and returns the space (munmap and MAP_FIXED).
fn remove(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    crate::charge::freeing(a, b - a);
    st.images.retain(|i| !i.overlaps(a, b));
    forget_points(st, a, b);
    rewrite::forget_blocks(a, b);
    divide_view(st, a)?;
    divide_view(st, b)?;
    divide_vma(st, a);
    divide_vma(st, b);
    // Their private pages go with them: nothing to save.
    let mut stubs = Vec::new();
    for s in views_em(st, a, b) {
        section::empty(s);
        if let Some(v) = st.views.remove(&s) {
            if matches!(*v.origin, Origin::Stubs) {
                stubs.push((s, s + v.len));
                rewrite::forget_blocks(s, s + v.len);
            }
            let gone: Vec<u64> = st.dirty.range(s..s + v.len).copied().collect();
            for p in gone {
                st.dirty.remove(&p);
            }
        }
    }
    let mut held = Vec::new();
    for (gi, gf) in st.managed.clone() {
        let (x, y) = (a.max(gi), b.min(gf));
        if x >= y {
            continue;
        }
        // What is neither free nor a file mapping is our own private memory.
        let mut outside: Vec<(u64, u64)> = cross(&st.free, x, y, |_, f| *f)
            .into_iter()
            .map(|s| (s, st.free[&s]))
            .collect();
        outside.extend(
            vmas_em(st, x, y)
                .into_iter()
                .filter(|s| matches!(st.vmas[s].obj, Obj::File(_)))
                .map(|s| (s, st.vmas[&s].end)),
        );
        outside.extend(stubs.iter().copied().filter(|&(i, f)| i < y && x < f));
        outside.sort_unstable();
        for (i, f) in less(x, y, &outside) {
            held.append(&mut section::return_private(i, f - i)?);
        }
        release_range(st, x, y);
    }
    held.dedup();
    for (base, top) in held {
        if is_free(st, base, top - base) {
            section::release(base, top - base)?;
        }
    }
    for s in vmas_em(st, a, b) {
        st.vmas.remove(&s);
    }
    Ok(())
}

fn points_in(st: &State, a: u64, b: u64) -> Vec<u64> {
    st.jit.range(a..b).copied().collect()
}

/// The memory is going away: so are its sites.
fn forget_points(st: &mut State, a: u64, b: u64) {
    for p in points_in(st, a, b) {
        st.jit.remove(&p);
        veh::remove_site(p);
    }
    drop_gates(st, a, b);
    // No thread may be in code that is unmapped, nor in a copy of it.
    let gone: Vec<u64> = st.copied.range(a..b).map(|(&p, _)| p).collect();
    for (at, len) in gone.iter().flat_map(|p| st.copied.remove(p)).flatten() {
        arrive::gone(at);
        st.spare.push((at, len));
    }
}

/// Puts back the bytes the program wrote. The touched page becomes writable.
fn restore_points(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    for p in points_in(st, a, b) {
        st.jit.remove(&p);
        veh::remove_site(p);
        put(st, p, 0x0F)?;
    }
    Ok(())
}

/// Writes the byte `p` of code, whose page is left writable.
fn put(st: &mut State, p: u64, byte: u8) -> Result<(), i64> {
    let page = p & !(PAGE - 1);
    if has_view(st, page) {
        section::protect(page, PAGE, PAGE_WRITECOPY)?;
        st.dirty.insert(page);
    } else {
        section::protect(page, PAGE, PAGE_READWRITE)?;
    }
    // SAFETY: page committed and writable just above.
    unsafe { crate::mem::write(p, 1, u64::from(byte)) };
    Ok(())
}

/// The pages in `[a, b)` are about to change or to be looked at again: they keep the protection
/// they have, which the caller changes if they run.
fn drop_gates(st: &mut State, a: u64, b: u64) {
    let before = st.stops.len();
    st.stops.retain(|o| {
        let stays = !(a..b).contains(&o.page);
        if !stays {
            // Nothing suspect runs until the caller is done. What is unmapped already does not.
            let _ = section::protect(o.page, PAGE, o.gate.closed());
        }
        stays
    });
    if st.stops.len() != before {
        set_stops(st);
    }
    if !st.gates.is_empty() {
        for p in st.gates.range(a..b).map(|(&p, _)| p).collect::<Vec<_>>() {
            st.gates.remove(&p);
        }
    }
}

/// Closes the pages of these `suspects`, as they have their final protection.
pub fn gate(suspects: &[u64]) {
    if suspects.is_empty() {
        return;
    }
    if state(|st| close(st, suspects)).is_err() {
        eprintln!("[loader] a page of code could not be protected");
        std::process::abort();
    }
}

fn close(st: &mut State, suspects: &[u64]) -> Result<(), i64> {
    for same in suspects.chunk_by(|a, b| a / PAGE == b / PAGE) {
        let page = same[0] & !(PAGE - 1);
        let mut gate = st.gates.remove(&page).unwrap_or_else(|| {
            let open = match protection(page) {
                PAGE_EXECUTE_READWRITE => PAGE_EXECUTE_READWRITE,
                _ => PAGE_EXECUTE_READ,
            };
            Gate::new(Vec::new(), open)
        });
        gate.suspects.extend_from_slice(same);
        section::protect(page, PAGE, gate.closed())?;
        st.gates.insert(page, gate);
    }
    Ok(())
}

/// Where a page has the bytes of a `syscall`, or may come to have them with the next page.
fn raw_suspects(st: &State, page: u64) -> Vec<u64> {
    // SAFETY: the callers only ask for committed pages that can be read.
    let bytes = unsafe { crate::mem::slice(page, PAGE as usize) };
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(next) = rewrite::reach::syscall_bytes(&bytes[at..]) {
        out.push(page + (at + next) as u64);
        at += next + 1;
    }
    if bytes[PAGE as usize - 1] == 0x0F {
        let next = page + PAGE;
        let fixed = st.vmas.range(..=page).next_back();
        let fixed = fixed.is_some_and(|(_, v)| v.end > next && !rwx(v.prot));
        // SAFETY: just seen to be readable.
        if !fixed || !readable(next) || unsafe { crate::mem::slice(next, 1) }[0] == 0x05 {
            out.push(next - 1);
        }
    }
    out
}

/// Opens the pages of `[a, b)`, anonymous code no one described, that have nothing suspect. In a
/// long range (the buffer of a JIT) each waits for the fault of its first use.
fn open_code(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    const AT_ONCE: u64 = 1 << 20;
    protect_regions(a, b - a, PAGE_READONLY)?;
    if b - a > AT_ONCE {
        return Ok(());
    }
    let mut from = a;
    for page in (a..b).step_by(PAGE as usize) {
        if !raw_suspects(st, page).is_empty() {
            if from < page {
                protect_regions(from, page - from, PAGE_EXECUTE_READ)?;
            }
            from = page + PAGE;
        }
    }
    if from < b {
        protect_regions(from, b - from, PAGE_EXECUTE_READ)?;
    }
    Ok(())
}

fn rwx(prot: u64) -> bool {
    prot & PROT_WRITE != 0 && prot & PROT_EXEC != 0
}

/// Has there been a region like that?
static RUNS: AtomicBool = AtomicBool::new(false);

/// Is the region of `addr` writable and executable for the program?
fn em_rwx(st: &State, addr: u64) -> bool {
    st.vmas
        .range(..=addr)
        .next_back()
        .is_some_and(|(_, v)| v.end > addr && rwx(v.prot))
}

fn protection(addr: u64) -> u32 {
    // SAFETY: zeroed structure filled by VirtualQuery.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(
            addr as *const _,
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        );
        info.Protect
    }
}

/// Can `page` be read?
pub fn readable(page: u64) -> bool {
    matches!(
        protection(page),
        PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
            | PAGE_EXECUTE_WRITECOPY
    )
}

/// What to do after a fault in executable memory.
pub enum Fault {
    /// Repeat the access.
    Retry,
    /// Run one instruction, at this `rip` and with this `rsp`, with its page unprotected.
    Step(u64, u64),
    /// Go on in a copy of the code.
    Go(u64),
    /// Do what the rewritten site there stands for, without getting to its int3.
    Site,
    /// There is no instruction there.
    Illegal,
}

/// Fault in code. RWX memory: the loader keeps each page either writable or executable, to look at
/// the code before it runs. A page with a gate: something is about to run in it. `kind` is the
/// Windows one: 1 write, 8 execute.
pub fn fault(addr: u64, kind: usize, rip: u64, rsp: u64) -> Option<Fault> {
    const WRITE: usize = 1;
    const EXECUTION: usize = 8;
    let page = addr & !(PAGE - 1);
    match kind {
        WRITE => written(outside_lock()?.as_mut()?, page, rip, rsp),
        EXECUTION => arrived(outside_lock()?.as_mut()?, page, rip, rsp),
        _ => None,
    }
}

fn written(st: &mut State, page: u64, rip: u64, rsp: u64) -> Option<Fault> {
    if !em_rwx(st, page) {
        return None;
    }
    match protection(page) {
        PAGE_EXECUTE_READ | PAGE_READONLY => {}
        PAGE_READWRITE | PAGE_EXECUTE_READWRITE => return Some(Fault::Retry),
        _ => return None,
    }
    restore_points(st, page, page + PAGE).ok()?;
    drop_gates(st, page, page + PAGE);
    let (rip, rsp) = arrive::original(rip, rsp).unwrap_or((rip, rsp));
    if rip & !(PAGE - 1) != page {
        protect_regions(page, PAGE, PAGE_READWRITE).ok()?;
        return Some(Fault::Retry);
    }
    // The instruction writes to its own page.
    protect_regions(page, PAGE, PAGE_READWRITE).ok()?;
    step_with(page, PAGE_EXECUTE_READWRITE, PAGE_READWRITE);
    Some(Fault::Step(rip, rsp))
}

/// Tells how many times something arrived at a page with a gate since the last execve.
pub fn trace_arrivals() {
    if crate::trace::enabled()
        && let Some(mut g) = outside_lock()
        && let Some(st) = g.as_mut()
    {
        tell_arrivals(st);
    }
}

fn tell_arrivals(st: &mut State) {
    const MOST: usize = 8;
    let mut pages: Vec<(u64, u64)> = std::mem::take(&mut st.arrivals).into_iter().collect();
    let all: u64 = pages.iter().map(|p| p.1).sum();
    trace!("{all} arrivals at {} pages with a gate", pages.len());
    pages.sort_by_key(|p| std::cmp::Reverse(p.1));
    for (page, times) in pages.into_iter().take(MOST) {
        let vma = st.vmas.range(..=page).next_back();
        let name = vma.map_or("", |(_, v)| v.name.as_str());
        trace!("{times} at 0x{page:x} {name}");
    }
}

/// Something jumps to `rip`, in `page` or in an instruction that ends there.
fn arrived(st: &mut State, page: u64, rip: u64, rsp: u64) -> Option<Fault> {
    if crate::trace::enabled() {
        *st.arrivals.entry(page).or_default() += 1;
    }
    match protection(page) {
        PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => {
            return Some(Fault::Retry);
        }
        PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY => {}
        _ => return None,
    }
    let mut gate = match st.gates.remove(&page) {
        Some(mut gate) => {
            if gate.written() {
                gate.suspects = raw_suspects(st, page);
                gate.copies.clear();
            }
            gate
        }
        None if runs(st, page) => {
            // The program must not write to it from here on without a fault.
            section::protect(page, PAGE, PAGE_READONLY).ok()?;
            Gate::new(raw_suspects(st, page), PAGE_EXECUTE_READ)
        }
        None => return None,
    };
    if gate.suspects.is_empty() {
        section::protect(page, PAGE, gate.open).ok()?;
        return Some(Fault::Retry);
    }
    gate.arrivals += 1;
    if gate.busy() && open_with_stops(st, page, &mut gate) {
        return Some(Fault::Retry);
    }
    if let Some(&copy) = gate.copies.get(&rip) {
        st.gates.insert(page, gate);
        return Some(Fault::Go(copy));
    }
    let next = match prove(st, page, rip, &mut gate) {
        Ok(found) => {
            if gate.suspects.is_empty() || at_once(st, page, rip, &mut gate) {
                section::protect(page, PAGE, gate.open).ok()?;
                return Some(Fault::Retry);
            }
            elsewhere(st, page, (rip, rsp), &found, &mut gate)
        }
        Err(what) => what,
    };
    section::protect(page, PAGE, gate.closed()).ok()?;
    let steps = matches!(next, Some(Fault::Step(..)));
    // While one thread steps, the others are stopped.
    let others = steps && !crate::threads::alone();
    if ((steps || matches!(next, Some(Fault::Site))) && gate.opened == 0 || others)
        && open_with_stops(st, page, &mut gate)
    {
        return Some(Fault::Retry);
    }
    if steps {
        // The instruction may write to its own page.
        let open = match gate.written() {
            true => PAGE_EXECUTE_READWRITE,
            false => PAGE_EXECUTE_READ,
        };
        step_with(page, open, gate.closed());
    }
    st.gates.insert(page, gate);
    next
}

/// Lets `page`, of a file, run in its place from the first time something comes to it, if the
/// processor can watch what is suspect in it besides what it watches already: most have an
/// instruction that nothing in the file proves to be one.
fn at_once(st: &mut State, page: u64, rip: u64, gate: &mut Gate) -> bool {
    let places = stops_of(gate);
    let watched: usize = st.stops.iter().map(|o| o.places.len()).sum();
    gate.opened == 0
        && !places.contains(&rip)
        && watched + places.len() <= breakpoints::MOST
        && open_with_stops(st, page, gate)
}

/// Is the code of `page` made by the program itself? It may read it, and write to what it made:
/// nothing but the `syscall`s is changed there.
fn generated(st: &State, page: u64) -> bool {
    let vma = st.vmas.range(..=page).next_back().map(|(_, v)| v);
    vma.is_some_and(|v| matches!(v.obj, Obj::Anon(None) | Obj::Closed) && v.name.starts_with('['))
}

/// Lets `page` run in its place, with the processor told to stop at what is suspect in it, and at
/// the prefixes it may have. `false`, with nothing changed, if that cannot be: the program writes to
/// the page unseen, or there are more places than the processor can watch.
fn open_with_stops(st: &mut State, page: u64, gate: &mut Gate) -> bool {
    gate.arrivals = 0;
    gate.opened += 1;
    let places = stops_of(gate);
    let most = breakpoints::MOST;
    if st.no_stops || gate.written() || places.len() > most || places.iter().any(|&p| blind(p)) {
        return false;
    }
    if !st.stops.is_empty() && !breakpoints::held() {
        distrust(st);
        return false;
    }
    while st.stops.iter().map(|o| o.places.len()).sum::<usize>() + places.len() > most {
        // The one opened first makes room.
        let old = st.stops.remove(0);
        if section::protect(old.page, PAGE, old.gate.closed()).is_err() {
            st.stops.insert(0, old);
            return false;
        }
        st.gates.insert(old.page, old.gate);
    }
    trace!("page 0x{page:x} runs, stopping at {places:x?}");
    let open = gate.open;
    let gate_now = std::mem::replace(gate, Gate::new(Vec::new(), open));
    st.stops.push(Open {
        page,
        gate: gate_now,
        places,
    });
    let set = set_stops(st) && section::protect(page, PAGE, open).is_ok();
    if !set {
        *gate = st.stops.pop().expect("put there above").gate;
        set_stops(st);
    }
    set
}

/// May an instruction that ends at `place` keep the processor from stopping there?
fn blind(place: u64) -> bool {
    const LONGEST: u64 = 15;
    let from = (place - LONGEST).max(place & !(PAGE - 1));
    let from = if readable(from - 1) {
        place - LONGEST
    } else {
        from
    };
    // SAFETY: the page of the gate, and the one before if it can be read.
    let bytes = unsafe { crate::mem::slice(from, (place - from) as usize) };
    (0..bytes.len()).any(|k| {
        let at = from + k as u64;
        let i = Decoder::with_ip(64, &bytes[k..], at, DecoderOptions::NONE).decode();
        !i.is_invalid() && i.next_ip() == place && arrive::blinds(&i)
    })
}

/// Where an instruction whose last two bytes are a suspect of `gate` may start.
fn stops_of(gate: &Gate) -> Vec<u64> {
    let mut all: Vec<u64> = Vec::new();
    for &at in &gate.suspects {
        all.push(at);
        for before in (at - 14..at).rev() {
            let page = before & !(PAGE - 1);
            // SAFETY: the page of the gate, or one just seen to be readable.
            let byte = (page == at & !(PAGE - 1) || readable(page))
                .then(|| unsafe { crate::mem::slice(before, 1) }[0]);
            if !byte.is_some_and(rewrite::reach::any_prefix) {
                break;
            }
            all.push(before);
        }
    }
    all
}

/// An exception came with other registers than those the threads were given (as far as
/// [`breakpoints::differ`] can tell). If they are lost, nothing is trusted to them again: the pages
/// they watched are closed, and stay so.
pub fn doubt_stops() {
    let Some(mut g) = outside_lock() else { return };
    if let Some(st) = g.as_mut()
        && !st.stops.is_empty()
        && !breakpoints::held()
    {
        distrust(st);
    }
}

/// The registers of the processor are for the tracer of this process from here on.
pub fn leave_stops() {
    state(|st| {
        if !st.no_stops {
            distrust(st);
        }
    });
}

fn distrust(st: &mut State) {
    trace!("the debug registers were taken away: no page runs by them from here on");
    st.no_stops = true;
    breakpoints::forget();
    for o in std::mem::take(&mut st.stops) {
        if section::protect(o.page, PAGE, o.gate.closed()).is_err() {
            eprintln!("[loader] could not close page 0x{:x}", o.page);
            std::process::abort();
        }
        st.gates.insert(o.page, o.gate);
    }
}

/// Tells every thread the places of `st.stops`.
fn set_stops(st: &State) -> bool {
    let places: Vec<u64> = (st.stops.iter())
        .flat_map(|o| o.places.iter().copied())
        .collect();
    breakpoints::set(&places)
}

/// The processor stopped at `rip`, or so it says (`stopped`). `None`: it was for something else.
pub fn came(rip: u64, rsp: u64, stopped: bool) -> Option<Fault> {
    let mut g = outside_lock()?;
    let st = g.as_mut()?;
    let here = st.stops.iter().position(|o| o.places.contains(&rip));
    let Some(k) = here else {
        // Another thread got here first, and the place is settled.
        return (stopped && breakpoints::own()).then_some(Fault::Retry);
    };
    let page = st.stops[k].page;
    section::protect(page, PAGE, st.stops[k].gate.closed()).ok()?;
    let gate = st.stops.remove(k).gate;
    st.gates.insert(page, gate);
    set_stops(st);
    arrived(st, page, rip, rsp)
}

/// A thread is about to run the program's code for the first time.
pub fn thread_born() {
    // With the lock: what is opened from here on counts this thread.
    let g = lock();
    if g.as_ref().is_some_and(|st| !st.stops.is_empty()) && !breakpoints::own() {
        eprintln!("[loader] a new thread could not be told where to stop");
        std::process::abort();
    }
}

/// In the child of a `fork`, whose thread is new to Windows.
pub fn in_child() {
    lock::in_child();
    crate::others::in_child();
    thread_born();
}

/// Follows the code from `rip`, patches the `syscall`s it comes to and takes out of the gate what
/// is settled. Returns what it found, or what to do if there is no code there.
fn prove(
    st: &mut State,
    page: u64,
    rip: u64,
    gate: &mut Gate,
) -> Result<BTreeMap<u64, arrive::Step>, Option<Fault>> {
    const LONGEST: u64 = 15;
    let end = page + PAGE;
    if rip >= end || rip + LONGEST <= page {
        return Err(None);
    }
    let from = rip.min(page);
    let to = end + if readable(end) { LONGEST } else { 0 };
    // SAFETY: the pages were just seen to be readable, and `rip` was being executed.
    let bytes = unsafe { crate::mem::slice(from, (to - from) as usize) }.to_vec();
    let site = |ip: u64| {
        // Sites not in the bytes at hand do not matter: nothing is followed there.
        let planted = bytes.get(ip.checked_sub(from)? as usize) == Some(&0xCC);
        planted.then(|| veh::site(ip)).flatten()
    };
    let mut found = arrive::reached(&bytes, from, from..end, rip, &site);
    if found.is_empty() {
        // Cut short by the end of what is mapped, or not an instruction.
        return Err((rip + LONGEST <= to).then_some(Fault::Illegal));
    }
    let mut sites = Vec::new();
    for (&ip, step) in &mut found {
        if !step.site && step.ins.code() == Code::Syscall {
            step.site = true;
            sites.push(step.ins);
            st.jit.insert(ip);
        }
    }
    let new: Vec<u64> = sites.iter().map(|i| i.ip()).collect();
    veh::add_sites(sites);
    for ip in new {
        put(st, ip, 0xCC).map_err(|_| None)?;
    }
    if !generated(st, page) {
        carry_off(st, page, gate, &found, (&bytes, from)).map_err(|_| None)?;
    }
    let site = |at: u64| found.get(&at).is_some_and(|s| s.site);
    gate.suspects.retain(|&at| !site(at) && !changed(at));
    Ok(found)
}

/// Is what is at `at` no longer the bytes of a `syscall`? The page can be read.
fn changed(at: u64) -> bool {
    // SAFETY: a suspect of a page that is there, seen in it before with the byte that follows.
    let byte = |at: u64| unsafe { crate::mem::slice(at, 1)[0] };
    byte(at) != 0x0F || readable(at + 1) && byte(at + 1) != 0x05
}

/// Moves the instructions of `page` that have a suspect inside, now that they are known to be
/// instructions, to stubs without those bytes (see [`rewrite::carry`]). `code` is what `found` was
/// found in, and where it is.
fn carry_off(
    st: &mut State,
    page: u64,
    gate: &Gate,
    found: &BTreeMap<u64, arrive::Step>,
    (code, from): (&[u8], u64),
) -> Result<(), i64> {
    let inside = |at: u64| {
        // The bytes may be in two instructions.
        [at, at + 1].into_iter().find_map(|at| {
            let (_, s) = found.range(..=at).next_back()?;
            let whole = s.ins.ip() >= page && s.ins.next_ip() <= page + PAGE;
            (whole && !s.site && s.ins.next_ip() > at && s.ins.len() >= 5).then_some(s.ins)
        })
    };
    let list: Vec<_> = gate.suspects.iter().filter_map(|&at| inside(at)).collect();
    if list.is_empty() || gate.written() {
        return Ok(());
    }
    let Some(at) = room_for_copy(st, page, PAGE) else {
        return Ok(());
    };
    let mut next = at;
    for ins in list {
        let pool = (next, at + PAGE - next);
        // Nobody runs in the page, and what is left of an instruction already begun is not read.
        if let Some((patch, end)) = rewrite::carry_off(&ins, code, from, pool) {
            let at = (ins.ip() - from) as usize;
            rewrite::plain::alone(ins.ip(), code[at..at + ins.len()].to_vec(), patch.clone());
            for (k, byte) in patch.into_iter().enumerate() {
                put(st, ins.ip() + k as u64, byte)?;
            }
            next = end.next_multiple_of(16);
        }
    }
    if next == at {
        not_used(st, at, PAGE);
        return Ok(());
    }
    section::protect(at, PAGE, PAGE_EXECUTE_READ)?;
    taken(st, page, at, PAGE);
    Ok(())
}

/// How to run what was `found` from `rip` without its page.
fn elsewhere(
    st: &mut State,
    page: u64,
    (rip, rsp): (u64, u64),
    found: &BTreeMap<u64, arrive::Step>,
    gate: &mut Gate,
) -> Option<Fault> {
    if let Some(entry) = copy_code(st, page, rip, found) {
        gate.copies.insert(rip, entry);
        return Some(Fault::Go(entry));
    }
    // An instruction that only works in its place, or for whose copy there is no room, alone.
    Some(if found[&rip].site {
        Fault::Site
    } else if arrive::blinds(&found[&rip].ins) {
        Fault::Illegal
    } else {
        Fault::Step(rip, rsp)
    })
}

/// The nearest free address above `page` for `len` bytes that a jump in the page reaches, or below
/// it. There, as in [`find`], only in the arena.
fn find_near(st: &State, len: u64, page: u64) -> Option<u64> {
    let grain = |at: u64| at & !(PAGE - 1);
    let above = (st.free.range(page..).map(|(&a, &b)| (align_up(a, PAGE), b)))
        .take_while(|&(a, _)| rewrite::in_range(a, &[page]))
        .find(|&(a, b)| b.saturating_sub(a) >= len);
    let below = || {
        (st.free.range(..page).rev())
            .take_while(|&(_, &b)| rewrite::in_range(b, &[page]))
            .map(|(&a, &b)| (a.max(st.heap_base), grain(b.saturating_sub(len))))
            .find(|&(a, at)| at >= a && rewrite::in_range(at, &[page]))
    };
    above.map(|(a, _)| a).or_else(|| below().map(|(_, at)| at))
}

/// `len` writable bytes near `page`: those of a copy no longer needed, of a block taken for copies
/// that has room, or of a new one. They are taken once `room` or `spare` leaves them out.
fn room_for_copy(st: &mut State, page: u64, len: u64) -> Option<u64> {
    let fits = |&(at, size): &(u64, u64)| size == len && rewrite::in_range(at, &[page]);
    if let Some(k) = st.spare.iter().position(fits) {
        let (at, _) = st.spare.swap_remove(k);
        section::protect(at, len, PAGE_READWRITE).ok()?;
        return Some(at);
    }
    let has = |&&(at, end): &&(u64, u64)| end - at >= len && rewrite::in_range(at, &[page]);
    if let Some(&(at, _)) = st.room.iter().find(has) {
        return Some(at);
    }
    let len = len.max(GRAN);
    // Pages next to each other reach the same, but for what is at the very end.
    const NEXT: u64 = 16 << 20;
    if (st.full.iter()).any(|&(near, least)| near.abs_diff(page) < NEXT && len >= least) {
        return None;
    }
    let at = match find_near(st, len, page) {
        Some(at) => {
            allocate_anon(st, at, len).ok()?;
            commit_rw(at, len).ok()?;
            at
        }
        None => match rewrite::allocate_outside(len, &[page], page + PAGE) {
            Some(at) => at,
            None => {
                trace!("no room for a copy of code near 0x{page:x}");
                const KEPT: usize = 16;
                if st.full.len() == KEPT {
                    st.full.remove(0);
                }
                st.full.push((page, len));
                return None;
            }
        },
    };
    st.room.push((at, at + len));
    Some(at)
}

/// What [`room_for_copy`] gave was not used.
fn not_used(st: &mut State, at: u64, len: u64) {
    if st.room.iter().all(|r| r.0 != at) {
        st.spare.push((at, len));
    }
}

/// What [`room_for_copy`] gave has code of `page` in it from here on.
fn taken(st: &mut State, page: u64, at: u64, len: u64) {
    if let Some(room) = st.room.iter_mut().find(|r| r.0 == at) {
        room.0 += len;
        st.room.retain(|r| r.0 != r.1);
    }
    st.copied.entry(page).or_default().push((at, len));
}

/// Puts a copy of `found`, or of its instruction at `rip` alone, near `page`; returns where to
/// enter it. The copies stay until the page is unmapped: some thread may be in them, and the frames
/// of its signals name their addresses.
fn copy_code(
    st: &mut State,
    page: u64,
    rip: u64,
    found: &BTreeMap<u64, arrive::Step>,
) -> Option<u64> {
    /// Most bytes one instruction becomes.
    const GROWTH: u64 = 40;
    let len = align_up(found.len() as u64 * GROWTH, PAGE);
    let at = room_for_copy(st, page, len)?;
    let copy = arrive::moved(found, rip, at).or_else(|| {
        let alone = BTreeMap::from([(rip, found[&rip])]);
        arrive::moved(&alone, rip, at)
    });
    let Some(copy) = copy.filter(|c| c.code.len() as u64 <= len) else {
        not_used(st, at, len);
        return None;
    };
    // SAFETY: the block just committed, long enough.
    unsafe { crate::mem::slice_mut(at, copy.code.len()) }.copy_from_slice(&copy.code);
    section::protect(at, len, PAGE_EXECUTE_READ).ok()?;
    taken(st, page, at, len);
    let entry = copy.entry;
    veh::add_sites(copy.sites.clone());
    arrive::made(copy);
    trace!("code at 0x{rip:x} runs in a copy at 0x{entry:x}");
    Some(entry)
}

/// An int3 with no registered site at `rip`: in RWX memory, is it still the program's? `true` asks
/// to repeat. With the lock held, no rewrite is half done.
pub fn point_changed(rip: u64, registered: impl FnOnce() -> bool) -> bool {
    let Some(g) = outside_lock() else {
        return false;
    };
    let Some(st) = g.as_ref() else { return false };
    // SAFETY: the int3 was just executed there; the region stays mapped while it is RWX.
    em_rwx(st, rip) && (unsafe { crate::mem::slice(rip, 1) }[0] != 0xCC || registered())
}

/// The single step of `fault` needs `page` unprotected, and maybe the one before too: an
/// instruction may be in two.
fn step_with(page: u64, open: u32, closed: u32) {
    let (new, none) = ((page, open, closed), (0, 0, 0));
    let [first, second] = STEP.get();
    STEP.set(match (first.0, second.0) {
        (0, _) => [new, none],
        (first, _) if first == page => [new, second],
        _ => [first, new],
    });
}

/// Unprotects the pages of the step [`fault`] asked for, right before it. They are open to every
/// thread, so the others are stopped until [`pause_step`]. `false`: they could not be.
pub fn begin_step() -> bool {
    if !crate::threads::alone() {
        let turn = crate::others::turn();
        if !crate::others::stop() {
            return false;
        }
        std::mem::forget(turn);
        LONE.set(true);
    }
    let all = (STEP.get().iter().filter(|p| p.0 != 0))
        .all(|&(page, open, _)| section::protect(page, PAGE, open).is_ok());
    if !all {
        pause_step();
    }
    all
}

/// The step came to an exception, its own at the end or another: before anything is done about it,
/// the pages are closed and the other threads go on. Takes no lock: they may have any.
pub fn pause_step() {
    if !LONE.get() {
        return;
    }
    LONE.set(false);
    for (page, _, closed) in STEP.get().into_iter().filter(|p| p.0 != 0) {
        if section::protect(page, PAGE, closed).is_err() {
            std::process::abort();
        }
    }
    crate::others::go_on();
    crate::others::end_turn();
}

/// End of the single step of `fault`.
pub fn step_rwx() -> bool {
    let pages = STEP.replace([(0, 0, 0); 2]).map(|p| p.0);
    for page in pages.into_iter().filter(|&p| p != 0) {
        let done = state(|st| {
            let closed = st.gates.get(&page).map_or(PAGE_READWRITE, Gate::closed);
            protect_regions(page, PAGE, closed)
        });
        if done.is_err() {
            eprintln!("[loader] could not protect page 0x{page:x}");
        }
    }
    pages[0] != 0
}

/// Mounts the views missing in the file mappings that cross [a, b) and rebuilds those that no longer
/// show the file.
fn update(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    let mut saved = Saved::new();
    for s in views_em(st, a, b) {
        if !st.views[&s].holds() {
            saved.append(&mut undo_view(st, s)?.1);
        }
    }
    for k in vmas_em(st, a, b) {
        let r = &st.vmas[&k];
        let Obj::File(m) = &r.obj else { continue };
        let (m, end) = (m.clone(), r.end);
        let covered: Vec<(u64, u64)> = views_em(st, k, end)
            .into_iter()
            .map(|s| (s, s + st.views[&s].len))
            .collect();
        for (i, f) in less(k, end, &covered) {
            let mut x = i;
            while x < f {
                let off = m.off + (x - k);
                let Some(t) = m.origin.span(off, f - x, m.shared && m.write)? else {
                    break;
                };
                let n = t.len;
                let v = View {
                    len: n,
                    visible: t.visible,
                    origin: Arc::clone(&m.origin),
                    off,
                    sec: t.sec,
                    sec_off: t.sec_off,
                    private: !m.shared,
                };
                mount_view(st, x, v, &saved)?;
                x += n;
            }
        }
    }
    Ok(())
}

/// Reserves the arena and the heap. Must be called before any other function of this module; calling
/// it again does nothing.
pub fn init() -> Result<(), String> {
    let mut g = lock();
    if g.is_some() {
        return Ok(());
    }
    let base = section::reserve_placeholder(None, ARENA_SIZE)
        .map_err(|e| format!("could not reserve the arena (errno {e})"))?;
    let mut st = State {
        home: base,
        heap_base: base,
        brk: base,
        heap_committed: base,
        vmas: BTreeMap::new(),
        views: BTreeMap::new(),
        free: BTreeMap::from([(base, base + ARENA_SIZE)]),
        managed: vec![(base, base + ARENA_SIZE)],
        grown: Vec::new(),
        dirty: BTreeSet::new(),
        jit: BTreeSet::new(),
        gates: BTreeMap::new(),
        stops: Vec::new(),
        no_stops: false,
        room: Vec::new(),
        full: Vec::new(),
        copied: BTreeMap::new(),
        spare: Vec::new(),
        arrivals: BTreeMap::new(),
        images: Vec::new(),
        lock_future: false,
        populate_future: false,
    };
    allocate_anon(&mut st, base, HEAP_RESERVE)
        .map_err(|e| format!("could not reserve the heap (errno {e})"))?;
    *g = Some(st);
    trace!("arena at 0x{base:x}");
    Ok(())
}

/// execve: undoes all of the program's mappings and leaves a new heap. The images named in
/// `keep` that are still as they were loaded stay where they are; returns their names. `fixed`: the
/// new program finds everything where any other run of it does.
pub fn reset(keep: &[u64], fixed: bool) -> Result<Vec<u64>, String> {
    let keep = if fixed { &[] } else { keep };
    state(|st| {
        if crate::trace::enabled() {
            tell_arrivals(st);
        }
        st.images.retain(|i| keep.contains(&i.ranges[0].0));
        let kept: Vec<u64> = st.images.iter().map(|i| i.ranges[0].0).collect();
        let mut holes: Vec<(u64, u64)> = st.images.iter().flat_map(|i| i.ranges.clone()).collect();
        holes.sort_unstable();
        for (a, b) in st.managed.clone() {
            for (x, y) in less(a, b, &holes) {
                remove(st, x, y).map_err(|e| format!("could not clear memory (errno {e})"))?;
            }
        }
        st.vmas.clear();
        st.dirty.clear();
        (st.lock_future, st.populate_future) = (false, false);
        if !st.stops.is_empty() {
            for o in std::mem::take(&mut st.stops) {
                section::protect(o.page, PAGE, o.gate.closed())
                    .map_err(|e| format!("could not close a page (errno {e})"))?;
                st.gates.insert(o.page, o.gate);
            }
            set_stops(st);
        }
        // The gates of the images that stay hold, but the copies are gone.
        for gate in st.gates.values_mut() {
            gate.copies.clear();
        }
        st.room.clear();
        st.full.clear();
        st.copied.clear();
        st.spare.clear();
        arrive::forget();
        let there = fixed && ensure_managed(st, FIXED_ARENA, FIXED_ARENA + ARENA_SIZE).is_ok();
        st.heap_base = if there { FIXED_ARENA } else { st.home };
        let base = st.heap_base;
        allocate_anon(st, base, HEAP_RESERVE)
            .map_err(|e| format!("could not reserve the heap (errno {e})"))?;
        st.brk = base;
        st.heap_committed = base;
        Ok(kept)
    })
}

/// Reserves `len` bytes of address (still without commit) in the arena, starting at `near` when possible.
pub fn reserve_near(len: u64, near: u64) -> Result<u64, String> {
    let len = align_up(len, PAGE);
    // Rewrite done with the lock held (mremap, madvise): no new block, the int3 stays.
    if WITH_LOCK.get() {
        return Err("memory locked".into());
    }
    state(|st| {
        let a = find(st, len, near, GRAN, false)
            .or_else(|| find(st, len, 0, GRAN, false))
            .ok_or("arena exhausted")?;
        allocate_anon(st, a, len).map_err(|e| format!("reservation failed (errno {e})"))?;
        Ok(a)
    })
}

/// Reserves `len` bytes of address (still without commit) in the arena.
pub fn reserve(len: u64) -> Result<u64, String> {
    reserve_near(len, 0)
}

/// Reserves and commits `[addr, addr+len)`, in whole 64 KB blocks: the image of a program that
/// is linked at fixed addresses, unmapped and mapped over like any other memory.
pub fn reserve_fixed(addr: u64, len: u64) -> Result<(), String> {
    state(|st| {
        ensure_managed(st, addr, addr + len)?;
        if !is_free(st, addr, len) {
            return Err(-ENOMEM);
        }
        allocate_anon(st, addr, len)
    })
    .map_err(|e| format!("could not reserve the image at 0x{addr:x} (errno {})", -e))?;
    commit_rw(addr, len)
}

/// Reserves `[addr, addr+len)` (still without commit) if it is free in the arena.
pub fn reserve_at(addr: u64, len: u64) -> bool {
    // Rewrite done with the lock held (mremap, madvise): no new block.
    !WITH_LOCK.get() && state(|st| is_free(st, addr, len) && allocate_anon(st, addr, len).is_ok())
}

/// Shows the patched pages at `off` of `sec` in the place of the image's own at `[a, b)`, which
/// nothing has written to, and the `len` bytes of stubs that follow them at `stubs`. `false`:
/// that cannot be, and everything is as it was.
pub fn show_patched(
    (a, b): (u64, u64),
    (stubs, len): (u64, u64),
    sec: &Arc<Section>,
    off: u64,
) -> bool {
    if WITH_LOCK.get() {
        return false;
    }
    state(|st| {
        let free = st.free.range(..=stubs).next_back().map(|(&x, &y)| (x, y));
        let view = st.views.range(..=a).next_back().map(|(&s, v)| (s, v));
        let Some(s) = view
            .filter(|(s, v)| {
                s + v.len >= b && v.private && matches!(*v.origin, Origin::Image { .. })
            })
            .map(|(s, _)| s)
        else {
            return false;
        };
        if !free
            .is_some_and(|(x, y)| stubs + len <= y && section::in_use(stubs, len, x, y).is_none())
        {
            return false;
        }
        let of_stubs = View {
            len,
            visible: len,
            origin: Arc::new(Origin::Stubs),
            off: 0,
            sec: Arc::clone(sec),
            sec_off: off + (b - a),
            private: false,
        };
        if mount_view(st, stubs, of_stubs, &Saved::new()).is_err() {
            return false;
        }
        occupy(st, stubs, stubs + len);
        let whole = st.views[&s].clone();
        let shown = undo_view(st, s).and_then(|(v, saved)| {
            // In one go: each piece that is mapped and cut again costs as much as this.
            for (from, to) in [(s, a), (a, b), (b, s + v.len)] {
                if from == to {
                    continue;
                }
                let mut piece = v.part(from - s, to - from);
                if from == a {
                    (piece.sec, piece.sec_off) = (Arc::clone(sec), off);
                    piece.visible = piece.len;
                }
                mount_view(st, from, piece, &saved)?;
            }
            Ok(())
        });
        if shown.is_ok() {
            return true;
        }
        for x in views_em(st, s, s + whole.len) {
            section::empty(x);
            st.views.remove(&x);
        }
        section::empty(stubs);
        st.views.remove(&stubs);
        release_range(st, stubs, stubs + len);
        if mount_view(st, s, whole, &Saved::new()).is_err() {
            eprintln!("[loader] the code at 0x{a:x} could not be mapped again");
            std::process::abort();
        }
        false
    })
}

/// Commits a reserved range with the protection `win`. Failure has no effect.
fn commit(a: u64, n: u64, win: u32) -> Result<(), i64> {
    // SAFETY: a range inside a reservation of the guest; VirtualAlloc fails if it is not valid.
    let ok = || unsafe { !VirtualAlloc(a as *const c_void, n as usize, MEM_COMMIT, win).is_null() };
    if ok() {
        return Ok(());
    }
    // `room` takes what is left for an instant, to see how much it is: here or in a neighbour.
    std::thread::sleep(std::time::Duration::from_millis(1));
    if ok() { Ok(()) } else { Err(-ENOMEM) }
}

/// RW commit of `addr..addr+len`, which must be inside private reservations.
pub fn commit_rw(addr: u64, len: u64) -> Result<(), String> {
    // The range may join more than one reservation, and VirtualAlloc does not cross the seam.
    section::regions(addr, len, |a, n, _| commit(a, n, PAGE_READWRITE)).map_err(|_| {
        format!(
            "commit failed at 0x{addr:x}: {}",
            std::io::Error::last_os_error()
        )
    })
}

/// VirtualProtect piece by piece; error if any stretch is not mapped.
fn protect_regions(addr: u64, len: u64, prot: u32) -> Result<(), i64> {
    // One call covers a range inside a single reservation, all committed; it changes nothing when
    // it cannot. Querying first costs time in proportion to the whole run of equal pages after
    // `addr`, which is huge in an arena that malloc opens bit by bit.
    if section::protect(addr, len, prot).is_ok() {
        return Ok(());
    }
    section::regions(addr, len, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Err(-ENOMEM);
        }
        section::protect(a, n, prot)
    })
}

/// Applies the final protection of already-written private memory.
fn finish(addr: u64, len: u64, prot: u64) -> Result<(), i64> {
    // Code no one described: each page is looked at when it is about to run (`fault`), and RWX
    // stays RW until then.
    let prot = match win_anon(prot) {
        PAGE_EXECUTE_READ => PAGE_READONLY,
        other => other,
    };
    protect_regions(addr, len, prot)
}

/// Part of an image view to patch: its address and size, the offset in the file it shows, where
/// file it is and the name of its bytes.
struct Patch {
    at: u64,
    len: u64,
    offset: u64,
    file: Arc<Origin>,
    origin: Option<rewrite::Origin>,
}

/// [`crate::elf::code_ranges`] of a mapped file.
fn code_of(source: &Source) -> Option<Vec<(u64, u64)>> {
    crate::elf::code_ranges(|at, out| source.read(at, out).is_ok())
}

/// Rewrites `[addr, addr+len)`, writable and just filled with what `c` shows, and returns the
/// suspects, for [`gate`] once the memory has its protection.
fn rewrite_copy(addr: u64, len: u64, c: &Copy) -> Vec<u64> {
    let code = code_of(&c.source);
    let read = |at: u64, out: &mut [u8]| c.source.read(at, out).is_ok();
    let Points {
        sites, suspects, ..
    } = rewrite::rewrite_code(addr, len, c.off, code.as_deref(), None, &read);
    veh::add_sites(sites);
    suspects
}

/// Patches the code in the image views of `[a, b)`, just mapped: only the pages with something to
/// patch become private copies. The first process to map some code reads it all to find them, which
/// brings it into the working set; that is then emptied, so that what never runs stays out, as on
/// Linux. The others find them by where the code is in the image.
fn patch_views(a: u64, b: u64) -> Result<(), i64> {
    let views: Vec<Patch> = state(|st| {
        views_em(st, a, b)
            .into_iter()
            .filter_map(|s| {
                let v = &st.views[&s];
                let (x, y) = (a.max(s), b.min(s + v.visible.next_multiple_of(PAGE)));
                // Confused with a content hash only by a chance of 1 in 2^128.
                let origin =
                    section::image_size(&v.sec).map(|size| [v.sec_off + (x - s), size << 1 | 1]);
                (x < y).then(|| Patch {
                    at: x,
                    len: y - x,
                    offset: v.off + (x - s),
                    file: Arc::clone(&v.origin),
                    origin,
                })
            })
            .collect()
    });
    for Patch {
        at,
        len: n,
        offset,
        file,
        origin,
    } in views
    {
        let source = match &*file {
            Origin::Image { node, .. } => Some(Source::Ram(Arc::clone(node))),
            _ => None,
        };
        let code = source.as_ref().and_then(code_of);
        if let Some(found) = rewrite::show(at, n, offset, code.as_deref(), origin) {
            veh::add_sites(found.sites);
            gate(&found.suspects);
            continue;
        }
        // Cut off while still clean, so that a later mapping over what follows the code (the
        // loader's `bss`) does not copy every patched page out and back.
        state(|st| {
            let end = (at + n).next_multiple_of(PAGE);
            divide_view(st, at & !(PAGE - 1))?;
            divide_view(st, end)
        })?;
        section::protect(at, n, PAGE_EXECUTE_WRITECOPY)?;
        let read = |at: u64, out: &mut [u8]| {
            (source.as_ref()).is_some_and(|source| source.read(at, out).is_ok())
        };
        let found = rewrite::rewrite_code(at, n, offset, code.as_deref(), origin, &read);
        veh::add_sites(found.sites);
        state(|st| {
            note_dirty(st, at, at + n);
            protect_views(st, at, at + n)
        })?;
        gate(&found.suspects);
        if found.read {
            section::trim(at, n);
        }
    }
    Ok(())
}

/// Maps `len` bytes at `addr` or at a free address, anonymous or from a file. A file becomes a view
/// of its section (shared, or copy-on-write when private). Executable and loader-generated
/// files become a copy in private memory.
pub fn mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> i64 {
    lock::mapping(len, flags, || map_new(addr, len, prot, flags, fd, off))
}

fn map_new(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> i64 {
    if len == 0 || !off.is_multiple_of(PAGE) {
        return -EINVAL;
    }
    let Some(len) = len.checked_add(PAGE - 1).map(|l| l & !(PAGE - 1)) else {
        return -ENOMEM;
    };
    let fixed = flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
    if fixed && !addr.is_multiple_of(PAGE) {
        return -EINVAL;
    }
    // Mapping /dev/zero is the same as asking for anonymous memory.
    let anon = flags & MAP_ANONYMOUS != 0 || files::is_zero(fd);
    let shared = flags & MAP_SHARED != 0;

    let name = (!anon).then(|| files::mapped_name(fd)).flatten();
    let name = name
        .as_deref()
        .unwrap_or(if anon && shared { SHARED } else { "[anon]" });
    // The source comes before touching the destination: an error must not destroy what MAP_FIXED would cover.
    let (mut map, mut copy) = (None, None);
    let mut code = false;
    if anon && shared && prot & PROT_EXEC == 0 {
        let made = RamNode::new().and_then(|n| n.set_len(len).map(|()| n));
        let node = match made {
            Ok(node) => node,
            Err(e) => return e,
        };
        map = Some(Map {
            origin: Arc::new(Origin::Ram(node)),
            off: 0,
            shared: true,
            write: true,
        });
    } else if !anon && let Some(o) = files::object(fd).filter(|o| o.device().is_some()) {
        // The ring of a sound device, which the offset chooses.
        let (node, at) = match o.device().map(|d| d.mapping(off)) {
            Some(Ok(found)) => found,
            Some(Err(e)) => return e,
            None => return -ENXIO,
        };
        map = Some(Map {
            origin: Arc::new(Origin::Ram(node)),
            off: at,
            shared,
            write: true,
        });
    } else if !anon {
        let source = match files::source(fd) {
            Ok(f) => f,
            Err(e) => return e,
        };
        // Code of an image file: a view of the image, copied only where it has to be patched.
        let view = match &source {
            Source::Ram(node) if prot & PROT_EXEC != 0 && prot & PROT_WRITE == 0 && !shared => {
                image_origin(node, off, shared)
            }
            _ => None,
        };
        if let Some(origin) = view {
            code = true;
            map = Some(Map {
                origin: Arc::new(origin),
                off,
                shared,
                write: true,
            });
        } else if prot & PROT_EXEC != 0 || matches!(source, Source::Generated(_)) {
            copy = Some(Copy {
                source: Arc::new(source),
                off,
                shared,
            });
        } else {
            match map_of(fd, off, shared, prot & PROT_WRITE != 0) {
                Ok(m) => map = Some(m),
                Err(e) => return e,
            }
        }
    }

    // What malloc asks for all the time: no file, no code, all of it usable.
    let plain = map.is_none()
        && copy.is_none()
        && !rwx(prot)
        && prot & PROT_WRITE != 0
        && win_anon(prot) == PAGE_READWRITE;
    // Linux only charges what is touched.
    let sparing = map.is_none() && copy.is_none() && spares(prot, len);
    let mut ready = false;
    // Mapping served by section views: no commit or copy afterwards.
    let por_view = map.is_some();
    let target = state(|st| -> Result<u64, i64> {
        let target = if fixed {
            let end = addr.checked_add(len).ok_or(-ENOMEM)?;
            ensure_managed(st, addr, end)?;
            if flags & MAP_FIXED_NOREPLACE != 0 && !is_free(st, addr, len) {
                return Err(-EEXIST);
            }
            if let Some(m) = &map
                && already_there(st, addr, end, m)
            {
                st.images.retain(|i| !i.overlaps(addr, end));
                drop_gates(st, addr, end);
                register(st, addr, len, prot, name, Obj::File(m.clone()));
                protect_views(st, addr, end)?;
                return Ok(addr);
            }
            remove(st, addr, end)?;
            addr
        } else {
            let hint = addr & !(PAGE - 1);
            // As Linux, the hint is taken whenever nothing is there, also far from what the
            // program already has: CUDA picks low addresses the card can reach that way.
            if hint != 0
                && (is_free(st, hint, len)
                    || hint.checked_add(len).is_some_and(|end| {
                        ensure_managed(st, hint, end).is_ok() && is_free(st, hint, len)
                    }))
            {
                hint
            } else {
                space(st, len, map.is_some()).ok_or(-ENOMEM)?
            }
        };
        match map {
            Some(m) => {
                occupy(st, target, target + len);
                register(st, target, len, prot, name, Obj::File(m));
                update(st, target, target + len)?;
            }
            None if plain && !sparing && section::allocate_committed(target, len) => {
                occupy(st, target, target + len);
                register(st, target, len, prot, "[anon]", Obj::Anon(None));
                ready = true;
            }
            None => allocate_anon(st, target, len)?,
        }
        Ok(target)
    });
    let target = match target {
        Ok(a) => a,
        Err(e) => return e,
    };
    if ready {
        return target as i64;
    }
    if por_view {
        if code && let Err(e) = patch_views(target, target + len) {
            return e;
        }
        return target as i64;
    }
    // Linux charges nothing for what cannot be accessed, and programs reserve far more than they
    // use that way (malloc: 64 MB for each thread; CUDA: 68 GiB). The commit comes with the
    // `mprotect` that opens it.
    if copy.is_none() && prot == 0 {
        state(|st| register(st, target, len, prot, "[anon]", Obj::Closed));
        return target as i64;
    }
    if sparing || commit_rw(target, len).is_err() {
        if copy.is_none() && may_wait(prot, len) {
            LAZILY.store(true, SeqCst);
            state(|st| register(st, target, len, prot, "[anon]", Obj::Closed));
            return target as i64;
        }
        return -ENOMEM;
    }
    if let Some(c) = &copy {
        // SAFETY: region committed as RW just above, with no alias.
        let dst = unsafe { crate::mem::slice_mut(target, len as usize) };
        if let Err(e) = c.source.read(c.off, dst) {
            return e;
        }
    }
    let mut suspects = Vec::new();
    let done = match &copy {
        Some(c) if prot & PROT_EXEC != 0 && !rwx(prot) => {
            suspects = rewrite_copy(target, len, c);
            protect_regions(target, len, win_anon(prot))
        }
        _ => finish(target, len, prot),
    };
    if let Err(e) = done {
        return e;
    }
    state(|st| register(st, target, len, prot, name, Obj::Anon(copy)));
    gate(&suspects);
    target as i64
}

/// Description of the mapping of the file open at `fd`.
fn map_of(fd: u64, off: u64, shared: bool, writable: bool) -> Result<Map, i64> {
    // For shared it matters whether the descriptor allows writing, for a later `mprotect`.
    let (src, write) = match files::map_source(fd, shared, true) {
        Ok(s) => (s, true),
        Err(e) if e == -EACCES && !(shared && writable) => {
            (files::map_source(fd, shared, false)?, false)
        }
        Err(e) => return Err(e),
    };
    let mut write = write;
    let origin = match src {
        MapSrc::File(f) => {
            crate::neighbors::announce();
            Origin::Disk {
                f,
                sec: Mutex::new(None),
                prot: section::file_prot(shared, write),
            }
        }
        MapSrc::Ram(node) => {
            // Write seal: there is no shared mapping that can write.
            if shared && node.sealed_for_write() {
                if writable {
                    return Err(-EPERM);
                }
                write = false;
            }
            image_origin(&node, off, shared).unwrap_or(Origin::Ram(node))
        }
    };
    Ok(Map {
        origin: Arc::new(origin),
        off,
        shared,
        write,
    })
}

/// The views of the image file for a private mapping of `node`, if its content is still there
/// and starts on a page boundary. Small files are not worth a view of their own.
fn image_origin(node: &Arc<RamNode>, off: u64, shared: bool) -> Option<Origin> {
    let (ptr, len) = node.image_bytes()?;
    if shared || len < crate::image::PAGED || off >= len {
        return None;
    }
    let (sec, at) = section::image_at(ptr)?;
    at.is_multiple_of(PAGE).then(|| Origin::Image {
        node: Arc::clone(node),
        sec,
        at,
        len,
    })
}

/// `shmdt`: undoes the shared memory mapping that starts at `addr`.
pub fn unmap_shm(addr: u64) -> i64 {
    state(|st| {
        let end = match st.vmas.get(&addr) {
            Some(v) if v.name.starts_with(SYSV) && matches!(v.obj, Obj::File(_)) => v.end,
            _ => return -EINVAL,
        };
        remove(st, addr, end).map_or_else(|e| e, |()| 0)
    })
}

/// Maps `len` bytes of a RAM file, shared, where the hint says (if free) or
/// wherever there is room. It is `shmat`, of the segment `key`.
pub fn map_ram(node: &Arc<RamNode>, len: u64, prot: u64, hint: u64, key: u32) -> Result<u64, i64> {
    let len = align_up(len.max(1), PAGE);
    let map = Map {
        origin: Arc::new(Origin::Ram(Arc::clone(node))),
        off: 0,
        shared: true,
        write: prot & PROT_WRITE != 0,
    };
    state(|st| {
        let a = if hint != 0 {
            if !hint.is_multiple_of(PAGE) || !is_free(st, hint, len) {
                return Err(-EINVAL);
            }
            hint
        } else {
            space(st, len, true).ok_or(-ENOMEM)?
        };
        occupy(st, a, a + len);
        let name = format!("{SYSV}{key:08x} (deleted)");
        register(st, a, len, prot, &name, Obj::File(map));
        update(st, a, a + len)?;
        Ok(a)
    })
}

/// Shared mapping of a RAM file, for its tests.
#[cfg(test)]
pub fn map_in(node: &Arc<RamNode>, off: u64, len: u64) -> u64 {
    init().expect("arena");
    let len = align_up(len, PAGE);
    let map = Map {
        origin: Arc::new(Origin::Ram(Arc::clone(node))),
        off,
        shared: true,
        write: true,
    };
    state(|st| {
        let a = space(st, len, true).expect("address space exhausted");
        occupy(st, a, a + len);
        let prot = PROT_READ | PROT_WRITE;
        register(st, a, len, prot, "[file]", Obj::File(map));
        update(st, a, a + len).expect("view");
        a
    })
}

/// munmap: returns memory and address.
pub fn munmap(addr: u64, len: u64) -> i64 {
    if len == 0 || !addr.is_multiple_of(PAGE) {
        return -EINVAL;
    }
    let Some(end) = len
        .checked_add(PAGE - 1)
        .and_then(|l| addr.checked_add(l & !(PAGE - 1)))
    else {
        return -EINVAL;
    };
    // What was written through a mapping of a server's file goes there before the view goes.
    let _ = crate::nfs::client::flush_all();
    state(|st| remove(st, addr, end)).map_or_else(|e| e, |()| 0)
}

/// mremap: shrinks, grows in place when there is room and, with `MREMAP_MAYMOVE`, moves
/// (`MREMAP_FIXED`: to `destination`).
pub fn mremap(old: u64, old_len: u64, new_len: u64, flags: u64, destination: u64) -> i64 {
    let mut old_len = align_up(old_len, PAGE);
    let new_len = align_up(new_len, PAGE);
    let fixed = flags & MREMAP_FIXED != 0;
    if !old.is_multiple_of(PAGE)
        || old_len == 0
        || new_len == 0
        || flags & !(MREMAP_MAYMOVE | MREMAP_FIXED) != 0
    {
        return -EINVAL;
    }
    if fixed
        && (flags & MREMAP_MAYMOVE == 0
            || !destination.is_multiple_of(PAGE)
            || (destination < old + old_len && old < destination + new_len))
    {
        return -EINVAL;
    }
    if new_len == old_len && !fixed {
        return old as i64;
    }
    if new_len < old_len {
        match munmap(old + new_len, old_len - new_len) {
            0 if !fixed => return old as i64,
            0 => old_len = new_len,
            e => return e,
        }
    }
    if new_len > old_len && !lock::may_grow(old, new_len - old_len) {
        return -EAGAIN;
    }
    // Where there is code to patch.
    let mut code = None;
    let r = state(|st| -> Result<u64, i64> {
        let end = old.checked_add(old_len).ok_or(-EINVAL)?;
        // The checks come before touching anything.
        st.vmas
            .range(..=old)
            .next_back()
            .filter(|(_, v)| v.end >= end)
            .ok_or(-EFAULT)?;
        let extra = new_len - old_len;
        let here = !fixed && is_free(st, end, extra);
        if !here && flags & MREMAP_MAYMOVE == 0 {
            return Err(-ENOMEM);
        }
        if fixed {
            ensure_managed(st, destination, destination + new_len)?;
            remove(st, destination, destination + new_len)?;
        }
        divide_view(st, old)?;
        divide_view(st, end)?;
        divide_vma(st, old);
        divide_vma(st, end);
        if st.vmas.get(&old).is_some_and(|v| v.prot != 0) {
            commit_rest(st, old, end)?;
        }
        let v = st.vmas.get(&old).cloned().ok_or(-EFAULT)?;
        let new = if here {
            old
        } else if fixed {
            destination
        } else {
            space(st, new_len, matches!(v.obj, Obj::File(_))).ok_or(-ENOMEM)?
        };
        let exec = v.prot & PROT_EXEC != 0;
        // Patches only work where they were made: code that moves is read and patched again.
        code = exec.then_some(if here { end } else { new });
        match &v.obj {
            Obj::File(m) => {
                let saved = if here {
                    Saved::new()
                } else {
                    let mut s = save(st, old, end)?;
                    remove(st, old, end)?;
                    if exec {
                        s.clear();
                    }
                    s
                };
                occupy(st, new, new + new_len);
                register(st, new, new_len, v.prot, &v.name, Obj::File(m.clone()));
                update(st, new, new + new_len)?;
                for (p, data) in saved {
                    restore(st, new + (p - old), &data)?;
                }
                protect_views(st, new, new + new_len)?;
            }
            Obj::Closed => {
                let (begin, n) = if here { (end, extra) } else { (new, new_len) };
                allocate_anon(st, begin, n)?;
                if !here {
                    remove(st, old, end)?;
                }
                register(st, new, new_len, v.prot, &v.name, Obj::Closed);
            }
            Obj::Anon(c) => {
                let (begin, n) = if here { (end, extra) } else { (new, new_len) };
                allocate_anon(st, begin, n)?;
                commit_rw(begin, n).map_err(|_| -ENOMEM)?;
                if !here {
                    restore_points(st, old, end)?;
                    protect_regions(old, old_len, PAGE_READONLY)?;
                    // SAFETY: [old, end) is readable and the destination is freshly committed.
                    unsafe {
                        let src = crate::mem::slice(old, old_len as usize);
                        crate::mem::slice_mut(new, old_len as usize).copy_from_slice(src);
                    }
                }
                // A file mapping that grows shows more of the file, not zeros.
                if let Some(c) = c {
                    // SAFETY: freshly committed part, not yet in use.
                    let dst = unsafe { crate::mem::slice_mut(new + old_len, extra as usize) };
                    c.source.read(c.off + old_len, dst)?;
                }
                if !here {
                    remove(st, old, end)?;
                }
                finish(begin, n, v.prot)?;
                register(st, new, new_len, v.prot, &v.name, v.obj.clone());
                if let Some(c) = c.as_ref().filter(|_| exec) {
                    let mut c = c.clone();
                    c.off += begin - new;
                    reload(st, begin, n, &c, v.prot)?;
                }
            }
        }
        code = code.filter(|_| matches!(v.obj, Obj::File(_)));
        // What moves or grows stays as locked as it was.
        lock::mark(st, new, new + new_len, v.locked);
        Ok(new)
    });
    match (r, code) {
        (Err(e), _) => e,
        (Ok(new), Some(from)) => match patch_views(from, new + new_len) {
            Ok(()) => new as i64,
            Err(e) => e,
        },
        (Ok(new), None) => new as i64,
    }
}

/// mincore: whether each page of the range is in memory. Every mapped page is answered as
/// resident (Windows' own paging is not looked at); a hole in the range is ENOMEM, which is how
/// programs such as Mesa probe a pointer.
pub fn mincore(addr: u64, len: u64, out: u64) -> i64 {
    if !addr.is_multiple_of(PAGE) {
        return -EINVAL;
    }
    let Some(end) = len
        .checked_next_multiple_of(PAGE)
        .and_then(|l| addr.checked_add(l))
    else {
        return -ENOMEM;
    };
    for (i, page) in (addr..end).step_by(PAGE as usize).enumerate() {
        let known = state(|st| {
            st.vmas
                .range(..=page)
                .next_back()
                .is_some_and(|(_, v)| v.end > page)
        });
        if !known && !mapped(page) {
            return -ENOMEM;
        }
        if out == 0 {
            return -EFAULT;
        }
        // SAFETY: the guest's vector, one byte per page.
        unsafe { crate::mem::write(out + i as u64, 1, 1) };
    }
    0
}

/// msync: writes to the file the range of the shared disk views.
pub fn msync(addr: u64, len: u64) -> i64 {
    let end = addr.saturating_add(align_up(len, PAGE));
    if let Err(e) = crate::nfs::client::flush_all() {
        return e;
    }
    state(|st| write(st, addr, end)).map_or_else(|e| e, |()| 0)
}

fn write(st: &State, a: u64, b: u64) -> Result<(), i64> {
    for s in views_em(st, a, b) {
        let v = &st.views[&s];
        if !v.private && matches!(*v.origin, Origin::Disk { .. }) {
            let (x, y) = (a.max(s), b.min(s + v.len));
            // A page without access cannot be written from here; Windows writes it on its own.
            section::regions(x, y - x, |r, n, info| {
                if info.State == MEM_COMMIT && info.Protect != PAGE_NOACCESS {
                    section::flush(r, n)
                } else {
                    Ok(())
                }
            })?;
        }
    }
    Ok(())
}

/// Writes to the file all the shared views (called on process exit).
pub fn flush_shared() {
    if let Some(st) = lock().as_ref()
        && let Err(e) = write(st, 0, u64::MAX >> 1)
    {
        eprintln!("[loader] flushing the views at exit failed (errno {e})");
    }
}

/// Unmaps the views of files on disk (already flushed), for a process with no thread left to use
/// them: while one exists Windows refuses to truncate the file.
pub fn release_disk_views() {
    if let Some(st) = lock().as_mut() {
        let views: Vec<(u64, u64)> = st
            .views
            .iter()
            .filter(|(_, v)| matches!(*v.origin, Origin::Disk { .. }))
            .map(|(&a, v)| (a, a + v.len))
            .collect();
        for (a, b) in views {
            if let Err(e) = remove(st, a, b) {
                eprintln!("[loader] unmapping the views at exit failed (errno {e})");
            }
        }
    }
}

/// Replaces a file mapping in [a, b) with private memory with the same content.
fn materialize(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    let Some(v) = st.vmas.get(&a) else {
        return Ok(());
    };
    let Obj::File(m) = v.obj.clone() else {
        return Ok(());
    };
    let (name, prot) = (v.name.clone(), v.prot);
    let mut data = vec![0u8; (b - a) as usize];
    for s in views_em(st, a, b) {
        let (x, y) = (a.max(s), b.min(s + st.views[&s].len));
        section::protect(x, y - x, PAGE_READONLY)?;
        // SAFETY: view piece, now readable.
        let src = unsafe { crate::mem::slice(x, (y - x) as usize) };
        data[(x - a) as usize..(y - a) as usize].copy_from_slice(src);
    }
    let source = match &*m.origin {
        Origin::Disk { f, .. } => Source::Disk(f.duplicate().map_err(|_| -ENOMEM)?),
        Origin::Ram(node) | Origin::Image { node, .. } => Source::Ram(Arc::clone(node)),
        Origin::Stubs => return Ok(()),
    };
    remove(st, a, b)?;
    allocate_anon(st, a, b - a)?;
    commit_rw(a, b - a).map_err(|_| -ENOMEM)?;
    // SAFETY: freshly committed as RW.
    unsafe { crate::mem::slice_mut(a, (b - a) as usize) }.copy_from_slice(&data);
    let copy = Copy {
        source: Arc::new(source),
        off: m.off,
        shared: m.shared,
    };
    register(st, a, b - a, prot, &name, Obj::Anon(Some(copy)));
    Ok(())
}

/// mprotect. For PROT_EXEC, the file mapping becomes a private copy and the code is rewritten.
pub fn mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    if !addr.is_multiple_of(PAGE) {
        return -EINVAL;
    }
    let len = align_up(len, PAGE);
    let Some(end) = addr.checked_add(len) else {
        return -ENOMEM;
    };
    state(|st| -> Result<(), i64> {
        // Code made in the data would leave its points behind: that image goes too.
        let exec = prot & PROT_EXEC != 0;
        st.images.retain(|i| {
            !if exec {
                i.overlaps(addr, end)
            } else {
                i.code_overlaps(addr, end)
            }
        });
        if rwx(prot) {
            RUNS.store(true, SeqCst);
        }
        let mut covered = 0;
        for k in vmas_em(st, addr, end) {
            let v = &st.vmas[&k];
            covered += v.end.min(end) - addr.max(k);
            let so_read = match &v.obj {
                Obj::File(m) => m.shared && !m.write,
                Obj::Anon(c) => c.as_ref().is_some_and(|c| c.shared),
                Obj::Closed => false,
            };
            if so_read && prot & PROT_WRITE != 0 {
                return Err(-EACCES);
            }
        }
        if covered < len {
            // Memory outside the registry, whose code no one looked at.
            restore_points(st, addr, end)?;
            drop_gates(st, addr, end);
            if prot & PROT_EXEC != 0 {
                let suspects: Vec<u64> = (addr..end)
                    .step_by(PAGE as usize)
                    .filter(|&p| readable(p))
                    .flat_map(|p| raw_suspects(st, p))
                    .collect();
                protect_regions(addr, len, win_anon(prot))?;
                return close(st, &suspects);
            }
            return protect_regions(addr, len, win_anon(prot));
        }
        restore_points(st, addr, end)?;
        drop_gates(st, addr, end);
        note_dirty(st, addr, end);
        divide_vma(st, addr);
        divide_vma(st, end);
        for k in vmas_em(st, addr, end) {
            let end = st.vmas[&k].end;
            if matches!(st.vmas[&k].obj, Obj::Closed) {
                open_closed(st, k, end, prot)?;
                continue;
            }
            if prot & PROT_EXEC != 0 && matches!(st.vmas[&k].obj, Obj::File(_)) {
                divide_view(st, k)?;
                divide_view(st, end)?;
                materialize(st, k, end)?;
            }
            let v = st.vmas.get_mut(&k).expect("region registered");
            v.prot = prot;
            if matches!(v.obj, Obj::File(_)) {
                protect_views(st, k, end)?;
            } else {
                open_anon(st, k, end, prot)?;
            }
        }
        join_vmas(st, addr, end);
        Ok(())
    })
    .map_or_else(|e| e, |()| 0)
}

/// Memory to be written and run opened in stretches from this size is committed as it is used: V8
/// opens 512 MB of it for each worker and uses little.
const LAZY: u64 = 16 << 20;
/// The same of any memory to be written, such as the stack of a thread, when there is no room for it
/// whole.
const LAZY_SHORT: u64 = 1 << 20;
/// Can a stretch Windows did not commit whole (the limit of the Job or the machine's) be committed
/// as it is used? As the overcommit of Linux: not when it could never fit in the machine. It is
/// not done from the start because each step of it takes an exception.
fn may_wait(prot: u64, len: u64) -> bool {
    prot & PROT_WRITE != 0 && len <= crate::sandbox::default_memory() as u64 * 2
}

/// Is it one of those, and not a short one, with so little left to commit that it is better not to
/// try?
fn spares(prot: u64, len: u64) -> bool {
    len >= LAZY_SHORT && may_wait(prot, len) && !room::spare(len, &room::FROM_WHOLE)
}

/// How much of it is committed at a time.
const LAZY_STEP: u64 = 64 << 10;
/// Is there any of it?
static LAZILY: AtomicBool = AtomicBool::new(false);
/// Parts of it committed until now.
static OPENED: AtomicU64 = AtomicU64::new(0);

/// `mprotect` of the region [k, end), reserved and perhaps committed in part. What opens is
/// committed with its protection in the same call.
fn open_closed(st: &mut State, k: u64, end: u64, prot: u64) -> Result<(), i64> {
    let reserve = |st: &mut State| {
        if prot != 0 {
            LAZILY.store(true, SeqCst);
        }
        section::regions(k, end - k, |a, n, info| match info.State {
            MEM_COMMIT => section::protect(a, n, win_anon(prot)),
            _ => Ok(()),
        })?;
        st.vmas.get_mut(&k).expect("region registered").prot = prot;
        Ok(())
    };
    if prot == 0 || rwx(prot) && end - k >= LAZY {
        return reserve(st);
    }
    let code = prot & PROT_EXEC != 0 && !rwx(prot);
    let win = if code { PAGE_NOACCESS } else { win_anon(prot) };
    // The range may join more than one reservation, and one call does not cross the seam.
    if spares(prot, end - k) {
        return reserve(st);
    }
    if commit(k, end - k, win).is_err()
        && let Err(e) = section::regions(k, end - k, |a, n, _| commit(a, n, win))
    {
        return if may_wait(prot, end - k) {
            reserve(st)
        } else {
            Err(e)
        };
    }
    let v = st.vmas.get_mut(&k).expect("region registered");
    (v.prot, v.obj) = (prot, Obj::Anon(None));
    if code {
        open_code(st, k, end)?;
    }
    Ok(())
}

/// Commits what is only reserved in the region [k, end), if it is one of those.
fn commit_rest(st: &mut State, k: u64, end: u64) -> Result<(), i64> {
    let v = st.vmas.get_mut(&k).expect("region registered");
    if matches!(v.obj, Obj::Closed) {
        section::regions(k, end - k, |a, n, info| match info.State {
            MEM_COMMIT => Ok(()),
            _ => commit_rw(a, n).map_err(|_| -ENOMEM),
        })?;
        v.obj = Obj::Anon(None);
    }
    Ok(())
}

/// Commits the part of an open region that `page` is in, if it is only reserved (`None` if not).
/// `Some(false)`: Windows has no memory to give.
fn commit_used(st: &State, page: u64) -> Option<bool> {
    if !LAZILY.load(SeqCst) {
        return None;
    }
    let (&k, v) = st.vmas.range(..=page).next_back()?;
    if v.end <= page || v.prot == 0 || !matches!(v.obj, Obj::Closed) {
        return None;
    }
    match protection(page) {
        0 => {}
        p if p & PAGE_GUARD != 0 => return Some(grow(st, page)),
        _ => return None,
    }
    let step = page & !(LAZY_STEP - 1);
    let (a, b) = (step.max(k), (step + LAZY_STEP).min(v.end));
    // Pages of the step may be committed already, with a protection of their own.
    let ok = section::regions(a, b - a, |a, n, info| match info.State {
        MEM_COMMIT => Ok(()),
        _ => commit_rw(a, n).map_err(|_| -ENOMEM),
    });
    OPENED.fetch_add(1, SeqCst);
    Some(ok.is_ok())
}

/// Windows refused the memory of `page`: as on Linux, whose `mmap` promises more than there is, the
/// OOM killer makes room, or this process is the one that ends.
fn starved(page: u64) {
    let again = || {
        outside_lock().is_none_or(|g| {
            g.as_ref()
                .is_none_or(|st| commit_used(st, page) != Some(false))
        })
    };
    if !crate::charge::starved(again) {
        crate::process::die_by_signal(crate::signals::SIGKILL);
    }
}

/// How far from the end of what is committed of a stack its last guard is, and how far each is from
/// the next. A guard is one page, and what is below it is not: Windows writes there the record of
/// the exception, with all the registers of the processor.
const UNDER_GUARD: u64 = 16 << 10;
const GUARDS_EACH: u64 = 12 << 10;
/// The most of a stack that has guards. A frame longer than a page may jump over some.
const GUARDED: u64 = 256 << 10;
/// What is committed of a stack at a time, the most first, and what has to be left for it.
const STACK_STEPS: [(u64, Option<room::Kept>); 4] = [
    (8 << 20, Some(room::FROM_STACKS)),
    (1 << 20, Some(room::FROM_STACKS)),
    // Only of one that grows: there may be thousands that never do.
    (512 << 10, None),
    (128 << 10, None),
];

/// A stack that ends at `top` and has up to `len` bytes. Windows writes the record of a fault on the
/// stack in use: a page of it that is not committed yet would end the process in silence instead of
/// being committed when touched. So a part of it is committed now, with guards near its end that
/// tell when the program gets there ([`grow`]). `false`: Windows has no memory for it.
pub fn commit_stack(top: u64, len: u64) -> bool {
    if !LAZILY.load(SeqCst) {
        return true;
    }
    let Some(g) = outside_lock() else { return true };
    let Some(st) = g.as_ref() else { return true };
    let Some((&k, v)) = st.vmas.range(..top).next_back() else {
        return true;
    };
    if v.end < top || v.prot == 0 || !matches!(v.obj, Obj::Closed) {
        return true;
    }
    let start = (top.saturating_sub(len) & !(PAGE - 1)).max(k);
    commit_down(start, align_up(top, PAGE), false)
}

/// Commits what Windows gives of the stack [start, end), from its end.
fn commit_down(start: u64, end: u64, grows: bool) -> bool {
    STACK_STEPS.iter().any(|(most, kept)| {
        let may = match kept {
            Some(kept) => room::spare(*most, kept),
            None => grows || *most <= 128 << 10,
        };
        if !may {
            return false;
        }
        let a = end.saturating_sub(*most).max(start);
        let ok = section::regions(a, end - a, |a, n, info| match info.State {
            // The guards of who had this stack before.
            MEM_COMMIT => without_guard(a, n, info.Protect),
            _ => commit_rw(a, n).map_err(|_| -ENOMEM),
        });
        if ok.is_ok() && a > start {
            let guarded = a + UNDER_GUARD..a + (most / 2).min(GUARDED);
            for page in guarded.step_by(GUARDS_EACH as usize) {
                let _ = section::protect(page, PAGE, PAGE_READWRITE | PAGE_GUARD);
            }
        }
        ok.is_ok()
    })
}

fn without_guard(a: u64, n: u64, protect: u32) -> Result<(), i64> {
    match protect & PAGE_GUARD {
        0 => Ok(()),
        _ => section::protect(a, n, protect & !PAGE_GUARD),
    }
}

/// The program got to `page`, a guard of a stack: commits more of it, further down. `false`:
/// Windows has no memory to give.
fn grow(st: &State, page: u64) -> bool {
    let vma = st.vmas.range(..=page).next_back();
    let Some((&k, v)) = vma.filter(|(_, v)| v.end > page && v.prot != 0) else {
        return true;
    };
    if !matches!(v.obj, Obj::Closed) {
        return true;
    }
    if commit_down(k, page, true) {
        // Those it jumped over, and `page`, which a system call may be about to use.
        let end = (page + GUARDED).min(v.end);
        let _ = section::regions(page, end - page, |a, n, info| match info.State {
            MEM_COMMIT => without_guard(a, n, info.Protect),
            _ => Ok(()),
        });
        return true;
    }
    let _ = section::protect(page, PAGE, win_anon(v.prot) | PAGE_GUARD);
    false
}

/// A guard of a stack was touched, at `addr`.
pub fn stack_grows(addr: u64) {
    let page = addr & !(PAGE - 1);
    // The loader itself, with the lock held: the program goes on with what it has.
    let Some(g) = outside_lock() else { return };
    let grown = g.as_ref().is_none_or(|st| grow(st, page));
    drop(g);
    if !grown {
        starved(page);
    }
}

/// `mprotect` of the anonymous region [k, end), all committed.
fn open_anon(st: &mut State, k: u64, end: u64, prot: u64) -> Result<(), i64> {
    if prot & PROT_EXEC != 0 && !rwx(prot) {
        open_code(st, k, end)?;
    } else {
        finish(k, end - k, prot)?;
    }
    Ok(())
}

const MADV_DONTNEED: u64 = 4;
const MADV_FREE: u64 = 8;
const MADV_REMOVE: u64 = 9;

/// madvise. `DONTNEED` on anonymous memory makes the next read see zeros, and on a private map of a
/// file shows the file again; `FREE` (anonymous only) lets Windows discard when it
/// needs to; `REMOVE` punches the file. The other advice values are just hints.
pub fn madvise(addr: u64, len: u64, advice: u64) -> i64 {
    if !addr.is_multiple_of(PAGE) || !matches!(advice, 0..=4 | 8..=21) {
        return -EINVAL;
    }
    let len = align_up(len, PAGE);
    let Some(end) = addr.checked_add(len) else {
        return -EINVAL;
    };
    // Holes made outside the lock: they may need to release and put back the views.
    let mut holes = Vec::new();
    let r = state(|st| -> Result<(), i64> {
        st.images.retain(|i| !i.overlaps(addr, end));
        let spans: Vec<(u64, u64, Obj)> = vmas_em(st, addr, end)
            .into_iter()
            .map(|k| {
                let v = &st.vmas[&k];
                let a = addr.max(k);
                (a, v.end.min(end), v.obj.ahead(a - k))
            })
            .collect();
        if spans.iter().map(|t| t.1 - t.0).sum::<u64>() < len {
            return Err(-ENOMEM);
        }
        if matches!(advice, MADV_DONTNEED | MADV_FREE) && lock::any(st, addr, end) {
            return Err(-EINVAL);
        }
        for (a, b, obj) in spans {
            if advice == MADV_DONTNEED && !(matches!(obj, Obj::File(_)) && runs(st, a)) {
                restore_points(st, a, b)?;
                drop_gates(st, a, b);
            }
            match (advice, &obj) {
                (MADV_DONTNEED, Obj::Anon(Some(c))) => {
                    let prot = st.vmas.range(..=a).next_back().map_or(0, |(_, v)| v.prot);
                    reload(st, a, b - a, c, prot)?;
                }
                (MADV_DONTNEED | MADV_FREE, Obj::Anon(None) | Obj::Closed) => {
                    give_back(a, b - a, advice == MADV_FREE)?
                }
                (MADV_FREE, _) => return Err(-EINVAL),
                // Code in a view carries its patches, and the file has nothing else to show.
                (MADV_DONTNEED, Obj::File(m)) if !m.shared && !runs(st, a) => {
                    divide_view(st, a)?;
                    divide_view(st, b)?;
                    for s in views_em(st, a, b) {
                        undo_view(st, s)?;
                    }
                    update(st, a, b)?;
                }
                (MADV_REMOVE, Obj::File(m)) if m.shared => {
                    holes.push((Arc::clone(&m.origin), m.off, b - a))
                }
                (MADV_REMOVE, Obj::File(_) | Obj::Anon(Some(_))) => return Err(-EACCES),
                (MADV_REMOVE, Obj::Anon(None) | Obj::Closed) => return Err(-EINVAL),
                _ => {}
            }
        }
        Ok(())
    });
    if let Err(e) = r {
        return e;
    }
    for (origin, off, n) in holes {
        let r = match &*origin {
            Origin::Ram(node) => node.punch(off, n),
            Origin::Disk { f, prot, .. } if *prot == PAGE_READWRITE => {
                files::punch_mapped(f, off, n)
            }
            Origin::Disk { .. } | Origin::Image { .. } | Origin::Stubs => Err(-EOPNOTSUPP),
        };
        if let Err(e) = r {
            return e;
        }
        follow();
    }
    0
}

fn runs(st: &State, addr: u64) -> bool {
    st.vmas
        .range(..=addr)
        .next_back()
        .is_some_and(|(_, v)| v.prot & PROT_EXEC != 0)
}

/// Discards what was written to the private copy and reads the file again, with the protection
/// `prot`.
fn reload(st: &mut State, addr: u64, len: u64, c: &Copy, prot: u64) -> Result<(), i64> {
    let exec = prot & PROT_EXEC != 0;
    section::regions(addr, len, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Ok(());
        }
        section::protect(a, n, PAGE_READWRITE)?;
        // SAFETY: region committed as RW, with no alias.
        let dst = unsafe { std::slice::from_raw_parts_mut(a as *mut u8, n as usize) };
        dst.fill(0);
        c.source.read(c.off + (a - addr), dst)?;
        if exec {
            return Ok(());
        }
        section::protect(a, n, info.Protect)
    })?;
    // Code comes back with the original instructions: rewrite before protecting.
    if exec && !rwx(prot) {
        let suspects = rewrite_copy(addr, len, c);
        protect_regions(addr, len, win_anon(prot))?;
        close(st, &suspects)?;
    }
    Ok(())
}

/// Committed pages of anonymous memory: `lazy` only marks them as discardable; otherwise they are
/// returned right away and come back zeroed, with the same protection.
fn give_back(addr: u64, len: u64, lazy: bool) -> Result<(), i64> {
    crate::charge::freeing(addr, len);
    section::regions(addr, len, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Ok(());
        }
        if lazy {
            section::discard(a, n);
            return Ok(());
        }
        // SAFETY: committed region of the guest arena.
        unsafe { VirtualFree(a as *mut c_void, n as usize, MEM_DECOMMIT) };
        // SAFETY: the same range, still reserved.
        let p = unsafe { VirtualAlloc(a as *const c_void, n as usize, MEM_COMMIT, info.Protect) };
        if p.is_null() { Err(-ENOMEM) } else { Ok(()) }
    })
}

/// brk(addr): addr == 0 queries the current break; failure returns the current break (Linux semantics).
pub fn brk(addr: u64) -> i64 {
    let limit = lock::future_limit();
    state(|st| {
        if addr == 0 || addr < st.heap_base || addr > st.heap_base + HEAP_RESERVE {
            return st.brk as i64;
        }
        let want = align_up(addr, PAGE);
        if want > st.heap_committed {
            let (from, n) = (st.heap_committed, want - st.heap_committed);
            if st.lock_future && lock::over(st, n, limit) || commit_rw(from, n).is_err() {
                return st.brk as i64;
            }
            st.heap_committed = want;
            register(
                st,
                from,
                n,
                PROT_READ | PROT_WRITE,
                "[heap]",
                Obj::Anon(None),
            );
        }
        if want < st.heap_committed {
            // As on Linux, the pages above the break are gone: the heap grows back with zeros,
            // which `calloc` counts on.
            let n = st.heap_committed - want;
            crate::charge::freeing(want, n);
            // SAFETY: committed pages of the heap, above the new break.
            if unsafe { VirtualFree(want as *mut c_void, n as usize, MEM_DECOMMIT) } == 0 {
                return st.brk as i64;
            }
            st.heap_committed = want;
            divide_vma(st, want);
            divide_vma(st, want + n);
            for k in vmas_em(st, want, want + n) {
                st.vmas.remove(&k);
            }
        }
        st.brk = addr;
        addr as i64
    })
}

/// Registers a mapping for /proc/self/maps (image and stack, set up by the loader). `program`: where
/// it starts in the file `name`, for a segment of an executable.
pub fn record(addr: u64, len: u64, perms: u64, name: &str, program: Option<u64>) {
    state(|st| {
        register(st, addr, len, perms, name, Obj::Anon(None));
        if program.is_some() {
            // It joined nothing: what is beside it has another name, or is of a program too.
            if let Some(v) = st.vmas.get_mut(&addr) {
                v.program = program;
            }
            join_vmas(st, addr, addr + len);
        }
    });
}

/// Is there a view on page `p`?
fn has_view(st: &State, p: u64) -> bool {
    st.views
        .range(..=p)
        .next_back()
        .is_some_and(|(s, v)| s + v.len > p)
}

/// Access fault at `addr`: if it is a file mapping that now reaches the page
/// (the file grew), mounts the view. `true` = repeat the access.
pub fn missing(addr: u64) -> bool {
    // The fault may come from the loader itself with the lock held: then there is nothing to do here.
    let Some(mut g) = outside_lock() else {
        return false;
    };
    let Some(st) = g.as_mut() else { return false };
    let page = addr & !(PAGE - 1);
    // With a view mounted the fault is a protection one, and the program's. Unless the view left and
    // came back between the fault and now (another cut): on a file, the access is repeated once each
    // time the views left. The same goes for anonymous memory whose reservation was cut.
    let vma = st.vmas.range(..=page).next_back();
    let vma = vma.filter(|(_, v)| v.end > page).map(|(_, v)| &v.obj);
    match commit_used(st, page) {
        Some(true) => return true,
        Some(false) => {
            // The other threads go on meanwhile.
            drop(g);
            starved(page);
            return true;
        }
        None => {}
    }
    // Another thread may have committed it in between: the same.
    let cuts = section::CUTS.load(SeqCst) + OPENED.load(SeqCst);
    let now = (addr, UNMOUNTS.load(SeqCst) + cuts);
    if has_view(st, page) {
        return matches!(vma, Some(Obj::File(_))) && REPEATED.replace(now) != now;
    }
    if matches!(vma, Some(Obj::Anon(_) | Obj::Closed)) {
        return cuts != 0 && REPEATED.replace(now) != now;
    }
    // Address at the end of the space: nothing covers it.
    let Some(end) = page.checked_add(PAGE) else {
        return false;
    };
    update(st, page, end).is_ok() && has_view(st, page)
}

/// Is `addr` in a file mapping, on a page after its end? (SIGBUS)
pub fn end_beyond(addr: u64) -> bool {
    let Some(g) = outside_lock() else {
        return false;
    };
    let Some(st) = g.as_ref() else { return false };
    let page = addr & !(PAGE - 1);
    let in_file = st
        .vmas
        .range(..=page)
        .next_back()
        .is_some_and(|(_, v)| v.end > page && matches!(v.obj, Obj::File(_)));
    in_file && !has_view(st, page)
}

/// Is anything of the guest mapped at `addr`? (distinguishes the two SIGSEGV faults)
pub fn mapped(addr: u64) -> bool {
    // SAFETY: zeroed structure filled by VirtualQuery.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(
            addr as *const _,
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        ) != 0
            && (info.State == MEM_COMMIT || reserved_at(addr))
    }
}

/// What of the guest is at `addr`, for the trace of a fault that ends the process.
pub fn describe(addr: u64) -> String {
    let Some(g) = outside_lock() else {
        return "the memory lock is taken".into();
    };
    let vma = g.as_ref().and_then(|st| {
        let (&start, v) = st.vmas.range(..=addr).next_back()?;
        (v.end > addr).then_some((start, v))
    });
    let Some((start, v)) = vma else {
        return "nothing mapped".into();
    };
    let state = match (protection(addr), &v.obj) {
        (0, Obj::Closed) if v.prot != 0 => ", its lazy commit failed",
        (0, _) => ", not committed",
        _ => "",
    };
    format!(
        "0x{start:x}-0x{:x} {} (prot {}){state}",
        v.end, v.name, v.prot
    )
}

/// Is `addr` in memory the guest has mapped and Elfo only reserved?
fn reserved_at(addr: u64) -> bool {
    let Some(g) = outside_lock() else {
        return false;
    };
    g.as_ref().is_some_and(|st| {
        st.vmas
            .range(..=addr)
            .next_back()
            .is_some_and(|(_, v)| v.end > addr && matches!(v.obj, Obj::Closed))
    })
}

/// Before handing a guest buffer to Windows: the kernel does not go through `missing`.
pub fn touch(addr: u64, len: usize) {
    ready(addr, len, true);
}

/// How many of the `len` bytes from `addr` on the program may read (or write) by its own
/// mappings, whatever Windows has there at the moment; those are made ready for the kernel to
/// copy. For who reaches into the memory other than by running (`process_vm_readv`).
pub fn reach(addr: u64, len: u64, write: bool) -> u64 {
    let end = addr.saturating_add(len);
    let need = if write { PROT_WRITE } else { PROT_READ };
    let allowed = {
        let Some(g) = outside_lock() else { return 0 };
        let Some(st) = g.as_ref() else { return 0 };
        let mut at = addr;
        while at < end {
            match st.vmas.range(..=at).next_back() {
                Some((_, v)) if v.end > at && v.prot & need != 0 => at = v.end,
                _ => break,
            }
        }
        at.min(end) - addr
    };
    ready(addr, allowed as usize, write);
    allowed
}

/// Commits, mounts and, to be written, opens what the kernel is about to copy at `addr`.
fn ready(addr: u64, len: usize, write: bool) {
    if WITH_LOCK.get() {
        return;
    }
    let mut g = match STATE.try_lock() {
        Ok(g) => held(g),
        // Whoever has it may be mapping a file, which takes long, and most calls have a buffer: there
        // is nothing to do where it can be read. Only a page that also runs may be closed to who
        // writes.
        Err(_) => {
            /// Past so many bytes, looking at each page costs more than the wait.
            const LOOKED: usize = 1 << 20;
            let end = addr.saturating_add(len as u64);
            let mut pages = (addr & !(PAGE - 1)..end).step_by(PAGE as usize);
            // The unit tests have no handler to answer for a page that is not there.
            if !cfg!(test)
                && len <= LOOKED
                && !(write && RUNS.load(SeqCst))
                && pages.all(|p| crate::sys::pointers::good(p.max(addr), false))
            {
                return;
            }
            lock()
        }
    };
    let Some(st) = g.as_mut() else { return };
    if len == 0 || st.vmas.is_empty() {
        return;
    }
    let (a, b) = (addr & !(PAGE - 1), addr.saturating_add(len as u64));
    // The kernel does not go through `fault`: the page becomes writable again beforehand.
    for p in (a..b).step_by(PAGE as usize) {
        if commit_used(st, p) == Some(false) {
            drop(g);
            starved(p);
            return ready(addr, len, write);
        }
        if write && em_rwx(st, p) && matches!(protection(p), PAGE_EXECUTE_READ | PAGE_READONLY) {
            drop_gates(st, p, p + PAGE);
            let ok = restore_points(st, p, p + PAGE)
                .and_then(|()| protect_regions(p, PAGE, PAGE_READWRITE));
            if ok.is_err() {
                eprintln!("[loader] could not release page 0x{p:x}");
            }
        }
    }
    let missing_view = vmas_em(st, a, b).into_iter().any(|k| {
        let v = &st.vmas[&k];
        let (x, y) = (a.max(k), b.min(v.end));
        matches!(v.obj, Obj::File(_))
            && (x & !(PAGE - 1)..y)
                .step_by(PAGE as usize)
                .any(|p| !has_view(st, p))
    });
    if missing_view && let Err(e) = update(st, a, align_up(b, PAGE)) {
        eprintln!("[loader] could not mount the mapping at 0x{addr:x} (errno {e})");
    }
}

/// The views come to show what other processes cut from files in memory. On disk, whoever shrinks a
/// mapped file asks the others first (see [`lend`]).
pub fn follow_others() {
    if CUTS_SEEN.load(SeqCst) != crate::ram::cuts() {
        follow();
    }
}

/// [`crate::ram::cuts`] when the views were last looked at.
static CUTS_SEEN: AtomicU64 = AtomicU64::new(0);

/// After a syscall that may have shrunk a file: the views come to show what is there. What is mapped
/// from the image stays as it was, and is most of a program.
pub fn follow() {
    let cuts = crate::ram::cuts();
    let mut g = lock();
    let Some(st) = g.as_mut() else { return };
    for (from, to) in may_change(st) {
        if let Err(e) = update(st, from, to) {
            eprintln!("[loader] could not adjust the mappings to the files (errno {e})");
        }
    }
    // Another thread that asks before this was done does it too.
    CUTS_SEEN.store(cuts, SeqCst);
}

/// The mappings of files that a guest can write to.
fn may_change(st: &State) -> Vec<(u64, u64)> {
    let file = |v: &Vma| match &v.obj {
        Obj::File(m) => matches!(*m.origin, Origin::Disk { .. } | Origin::Ram(_)),
        _ => false,
    };
    let list = st.vmas.iter().filter(|(_, v)| file(v));
    list.map(|(&from, v)| (from, v.end)).collect()
}

/// Removes all the disk file views; returns their private pages.
fn release_disk(st: &mut State) -> Result<Saved, i64> {
    let mut saved = Saved::new();
    for s in st.views.keys().copied().collect::<Vec<_>>() {
        if matches!(*st.views[&s].origin, Origin::Disk { .. }) {
            saved.append(&mut undo_view(st, s)?.1);
        }
    }
    // The section kept for the next stretch also pins the file.
    for v in st.vmas.values() {
        if let Obj::File(m) = &v.obj
            && let Origin::Disk { sec, .. } = &*m.origin
        {
            sec.lock().expect("section mutex poisoned").take();
        }
    }
    UNMOUNTS.fetch_add(1, SeqCst);
    Ok(saved)
}

/// Mounts again what `release_disk` removed, with the size each file has now.
fn restore_disk(st: &mut State, saved: Saved) -> Result<(), i64> {
    update(st, 0, u64::MAX >> 1)?;
    for (p, data) in saved {
        restore(st, p, &data)?;
    }
    Ok(())
}

/// Runs `f` with no disk file view in this process (another process is going to cut one).
/// Whoever touches a mapping meanwhile waits at the fault.
pub fn lend(f: impl FnOnce()) {
    let mut g = lock();
    let Some(st) = g.as_mut() else { return f() };
    let saved = release_disk(st);
    f();
    if let Err(e) = saved.and_then(|s| restore_disk(st, s)) {
        eprintln!("[loader] could not restore the mappings (errno {e})");
    }
}

fn mapped_elsewhere(e: &io::Error) -> bool {
    e.raw_os_error() == Some(ERROR_USER_MAPPED_FILE as i32)
}

/// Windows refuses to cut or punch a file with a mapped view, and Linux allows it: removes the disk
/// views (this process's and, if needed, the others'), repeats the operation and puts them back with the
/// size the file came to have.
pub fn with_disk_loose<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    match op() {
        Err(e) if mapped_elsewhere(&e) => {}
        r => return r,
    }
    let time = crate::neighbors::time();
    let mut g = lock();
    let failed = |_| io::Error::from(io::ErrorKind::Other);
    let saved = match g.as_mut() {
        Some(st) => release_disk(st).map_err(failed)?,
        None => Saved::new(),
    };
    let mut r = op();
    if matches!(&r, Err(e) if mapped_elsewhere(e)) {
        let _loose = time.ask();
        r = op();
    }
    if let Some(st) = g.as_mut() {
        restore_disk(st, saved).map_err(failed)?;
    }
    r
}

/// Where an address is, for the trace: the name of its region and the offset in the file.
pub fn place(addr: u64) -> String {
    let Some(g) = outside_lock() else {
        return String::new();
    };
    let Some((start, r)) = g
        .as_ref()
        .and_then(|st| st.vmas.range(..=addr).next_back())
        .filter(|(_, r)| addr < r.end)
    else {
        return "unmapped".into();
    };
    let off = match &r.obj {
        Obj::File(m) => m.off,
        Obj::Anon(Some(c)) => c.off,
        Obj::Anon(None) | Obj::Closed => 0,
    };
    format!("{}+{:#x}", r.name, addr - start + off)
}

/// A mapping as /proc shows it.
pub struct Region {
    pub start: u64,
    pub end: u64,
    pub kind: Kind,
    /// Its line in /proc/<pid>/maps.
    pub line: String,
    /// The `VmFlags` of smaps.
    pub flags: String,
    pub locked: bool,
}

/// What the pages of a mapping are counted as.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Anonymous,
    File,
    /// Shared memory without a file on a disk.
    Shared,
}

impl Vma {
    fn kind(&self) -> Kind {
        match self.obj {
            _ if self.name == SHARED => Kind::Shared,
            Obj::File(_) => Kind::File,
            Obj::Anon(_) | Obj::Closed => Kind::Anonymous,
        }
    }
}

/// A mapping without what it takes to name it.
pub struct Extent {
    pub start: u64,
    pub end: u64,
    pub kind: Kind,
    pub writable: bool,
    pub executable: bool,
    pub stack: bool,
    /// Of the program or its interpreter, as loaded.
    pub program: bool,
}

/// Where the mappings are, in order.
pub fn extents() -> Vec<Extent> {
    let g = lock();
    let vmas = g.as_ref().into_iter().flat_map(|st| &st.vmas);
    vmas.map(|(&start, v)| Extent {
        start,
        end: v.end,
        kind: v.kind(),
        writable: v.prot & PROT_WRITE != 0,
        executable: v.prot & PROT_EXEC != 0,
        stack: v.name == "[stack]",
        program: v.program.is_some(),
    })
    .collect()
}

/// The mappings, in order.
pub fn regions() -> Vec<Region> {
    // What a file is called and its inode take the file table, which comes before this lock.
    let found: Vec<(u64, Vma)> = {
        let g = lock();
        let Some(st) = g.as_ref() else {
            return Vec::new();
        };
        st.vmas.iter().map(|(&a, v)| (a, v.clone())).collect()
    };
    found.into_iter().map(|(a, v)| region(a, &v)).collect()
}

fn region(start: u64, r: &Vma) -> Region {
    let perm = |bit: u64, c: char| if r.prot & bit != 0 { c } else { '-' };
    let (shared, off) = match &r.obj {
        Obj::File(m) => (m.shared, m.off),
        Obj::Anon(Some(c)) => (c.shared, c.off),
        Obj::Anon(None) | Obj::Closed => (r.name == SHARED, r.program.unwrap_or(0)),
    };
    let behind = match &r.obj {
        Obj::Anon(Some(c)) => Behind::Copy(Arc::clone(&c.source)),
        Obj::Anon(None) | Obj::Closed if r.program.is_some() => Behind::Name,
        Obj::Anon(None) | Obj::Closed => Behind::Nothing,
        Obj::File(m) => match &*m.origin {
            Origin::Ram(node) if r.name == SHARED => Behind::Shared(Arc::clone(node)),
            Origin::Ram(node) | Origin::Image { node, .. } => Behind::Ram(Arc::clone(node)),
            Origin::Disk { f, .. } => Behind::Disk(Arc::clone(f)),
            Origin::Stubs => Behind::Nothing,
        },
    };
    let head = format!(
        "{start:08x}-{:08x} {}{}{}{} {off:08x}",
        r.end,
        perm(PROT_READ, 'r'),
        perm(PROT_WRITE, 'w'),
        perm(PROT_EXEC, 'x'),
        if shared { 's' } else { 'p' },
    );
    let mut flags: String = [(PROT_READ, "rd "), (PROT_WRITE, "wr "), (PROT_EXEC, "ex ")]
        .iter()
        .filter(|(bit, _)| r.prot & bit != 0)
        .map(|(_, f)| *f)
        .collect();
    if shared {
        flags.push_str("sh ms ");
    }
    flags.push_str("mr mw me ");
    if r.name == "[stack]" {
        flags.push_str("gd ");
    }
    if r.locked {
        flags.push_str("lo ");
    }
    Region {
        locked: r.locked,
        start,
        end: r.end,
        kind: r.kind(),
        line: maps::finish(&head, &r.name, &behind),
        flags,
    }
}

pub fn maps_text() -> String {
    regions().into_iter().map(|r| r.line).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::MEM_RELEASE;

    const O_RDWR: u64 = 2;
    const O_CREAT: u64 = 0o100;
    const O_TRUNC: u64 = 0o1000;
    const RW: u64 = PROT_READ | PROT_WRITE;
    const MAP_PRIVATE: u64 = 0x02;
    /// Tests that use the global state of `mm` run one at a time.
    pub(crate) static LOCK: Mutex<()> = Mutex::new(());

    /// Sets up its own root directory and the arena; deletes the directory at the end.
    struct Root(
        std::path::PathBuf,
        #[allow(dead_code)] MutexGuard<'static, ()>,
    );

    impl Root {
        fn new(name: &str) -> Root {
            let t = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target/tmp"))
                .join(format!("elfo-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            files::init(dir.clone(), &["/tmp".to_string()]);
            init().unwrap();
            Root(dir, t)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn create(path: &str, content: &[u8]) -> u64 {
        let fd = files::open(path, O_RDWR | O_CREAT | O_TRUNC);
        assert!(fd >= 0, "{path}: open returned {fd}");
        let n = files::write(fd as u64, content);
        assert_eq!(n, content.len() as i64, "{path}");
        fd as u64
    }

    fn map(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> u64 {
        let a = mmap(addr, len, prot, flags, fd, off);
        assert!(a > 0, "mmap returned {a}");
        a as u64
    }

    fn byte(x: u64) -> u8 {
        touch(x, 1);
        // SAFETY: page the test knows is mapped and readable.
        unsafe { *(x as *const u8) }
    }

    fn put(x: u64, v: u8) {
        touch(x, 1);
        // SAFETY: page the test knows is mapped as RW.
        unsafe { *(x as *mut u8) = v }
    }

    /// Win32 protection of the page, or 0 if there is no memory in it (access faults).
    fn protection(a: u64) -> u32 {
        let mut p = 0;
        section::regions(a, PAGE, |_, _, info| {
            if info.State == MEM_COMMIT {
                p = info.Protect;
            }
            Ok(())
        })
        .unwrap();
        p
    }

    fn accessible(a: u64) -> bool {
        touch(a, 1);
        !matches!(protection(a), 0 | PAGE_NOACCESS)
    }

    fn free_slot(a: u64, len: u64) -> bool {
        state(|st| is_free(st, a, len))
    }

    #[test]
    fn private_mapping_is_copy_on_write() {
        let root = Root::new("mmp");
        let mut content = vec![0u8; PAGE as usize];
        content[..4].copy_from_slice(b"ABCD");
        for path in ["/priv.bin", "/tmp/priv.bin"] {
            let fd = create(path, &content);
            let a = map(0, PAGE, RW, MAP_PRIVATE, fd, 0);
            let s = map(0, PAGE, RW, MAP_SHARED, fd, 0);
            // While it does not write, the private mapping sees what the others write.
            put(s + 1, b'x');
            assert_eq!((byte(a), byte(a + 1)), (b'A', b'x'), "{path}");
            put(a, b'Z');
            assert_eq!((byte(a), byte(s)), (b'Z', b'A'), "{path}");
            assert_eq!(msync(a, PAGE), 0);
            let mut read = [0u8];
            assert_eq!(files::pread(fd, 0, &mut read), Ok(1));
            assert_eq!(read[0], b'A');
            assert_eq!((munmap(a, PAGE), munmap(s, PAGE)), (0, 0));
            files::close(fd);
        }
        assert_eq!(&std::fs::read(root.0.join("priv.bin")).unwrap()[..2], b"Ax");
    }

    #[test]
    fn shared_mapping_of_disk_and_temp_fs_by_section() {
        let root = Root::new("mm");
        let zeros = vec![0u8; PAGE as usize];
        let fd = create("/data.bin", &zeros);
        let addr = map(0, PAGE, RW, MAP_SHARED, fd, 0);
        put(addr, 0xAB);
        assert_eq!(msync(addr, PAGE), 0);
        assert_eq!(std::fs::read(root.0.join("data.bin")).unwrap()[0], 0xAB);
        assert_eq!(munmap(addr, PAGE), 0);
        files::close(fd);

        let fd = create("/tmp/x.bin", &zeros);
        let addr = map(0, PAGE, RW, MAP_SHARED, fd, 0);
        put(addr, 0xCD);
        // Grows the file with the mapping active.
        let sevens = [7u8; PAGE as usize];
        assert_eq!(files::pwrite(fd, 5 * PAGE, &sevens), Ok(PAGE as usize));
        assert_eq!(byte(addr), 0xCD, "view lost its content on growing");
        let mut buf = [0u8; 1];
        assert_eq!(files::pread(fd, 0, &mut buf), Ok(1));
        assert_eq!(buf[0], 0xCD);
        assert_eq!(munmap(addr, PAGE), 0);
        files::close(fd);
    }

    #[test]
    fn munmap_partial_and_exact_in_pages() {
        let root = Root::new("mmu");
        let content = vec![9u8; (256 << 10) + 100];
        let size = content.len() as u64;
        for path in ["/large.bin", "/tmp/large.bin"] {
            for flags in [MAP_SHARED, MAP_PRIVATE] {
                let fd = create(path, &content);
                let a = map(0, size, RW, flags, fd, 0);
                // Private write before the cut: survives the remapping of the leftovers.
                put(a + 8, 1);
                put(a + 5 * PAGE, 2);
                assert_eq!(munmap(a + PAGE, 3 * PAGE), 0);
                assert!(free_slot(a + PAGE, 3 * PAGE), "{path}");
                assert_eq!(protection(a + PAGE), 0);
                assert_eq!((byte(a + 8), byte(a + 4 * PAGE)), (1, 9), "{path}");
                assert_eq!(byte(a + 5 * PAGE), 2, "{path} flags={flags}");
                put(a + (200 << 10), 3);
                assert_eq!(byte(a + (200 << 10)), 3);
                assert_eq!(munmap(a, size), 0);
                assert!(free_slot(a, size.next_multiple_of(PAGE)));
                files::close(fd);
            }
        }
        assert_eq!(
            std::fs::read(root.0.join("large.bin")).unwrap()[200 << 10],
            9,
            "the last (private) open recreated the file"
        );
    }

    #[test]
    fn dontneed_on_private_copy_rereads_the_file() {
        const MADV_NORMAL: u64 = 0;
        let _root = Root::new("mmd");
        let content: Vec<u8> = (0..4 * PAGE).map(|i| (i / PAGE) as u8 + 1).collect();
        for path in ["/priv.bin", "/tmp/priv.bin"] {
            let fd = create(path, &content);
            // Two pages of the file starting from the second.
            let a = map(0, 2 * PAGE, RW, MAP_PRIVATE, fd, PAGE);
            files::close(fd);
            put(a, 99);
            put(a + PAGE, 99);
            assert_eq!(madvise(a, PAGE, MADV_NORMAL), 0);
            assert_eq!(byte(a), 99);
            assert_eq!(madvise(a, PAGE, MADV_FREE), -EINVAL);
            // Only the second page, and it was read-only.
            assert_eq!(mprotect(a + PAGE, PAGE, PROT_READ), 0);
            assert_eq!(madvise(a + PAGE, PAGE, MADV_DONTNEED), 0);
            assert_eq!((byte(a), byte(a + PAGE)), (99, 3), "{path}");
            assert_eq!(protection(a + PAGE), PAGE_READONLY);
            // mremap takes the source along and growth shows the rest of the file.
            assert_eq!(mprotect(a + PAGE, PAGE, RW), 0);
            let b = mremap(a, 2 * PAGE, 3 * PAGE, 1, 0);
            assert!(b > 0, "mremap returned {b}");
            let b = b as u64;
            assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (99, 3, 4));
            put(b + 2 * PAGE, 99);
            assert_eq!(madvise(b, 3 * PAGE, MADV_DONTNEED), 0);
            assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (2, 3, 4));
            assert_eq!(munmap(b, 3 * PAGE), 0);
        }
    }

    #[test]
    fn memory_without_access_is_only_reserved() {
        let _root = Root::new("mmn");
        let state_of = |addr: u64| {
            // SAFETY: zeroed structure filled by VirtualQuery.
            unsafe {
                let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                let size = size_of::<MEMORY_BASIC_INFORMATION>();
                VirtualQuery(addr as *const _, &mut info, size);
                info.State
            }
        };
        let anon = MAP_PRIVATE | MAP_ANONYMOUS;
        // The arena of an allocator: a large stretch of which the start opens.
        let len = 64 << 20;
        let a = map(0, len, 0, anon, 0, 0);
        assert_ne!(state_of(a), MEM_COMMIT);
        assert!(mapped(a));
        assert_eq!(mprotect(a, 4 * PAGE, RW), 0);
        assert_eq!(protection(a), PAGE_READWRITE);
        assert_ne!(state_of(a + 4 * PAGE), MEM_COMMIT);
        put(a, 7);
        assert_eq!(madvise(a, len, MADV_DONTNEED), 0);
        assert_eq!(byte(a), 0);
        // It moves still closed, and what was written goes along.
        put(a, 8);
        let b = mremap(a + 4 * PAGE, 4 * PAGE, 8 * PAGE, MREMAP_MAYMOVE, 0);
        assert!(b > 0, "mremap returned {b}");
        assert_ne!(state_of(b as u64), MEM_COMMIT);
        assert_eq!(mprotect(b as u64, 8 * PAGE, RW), 0);
        assert_eq!(byte(b as u64), 0);
        assert_eq!(munmap(b as u64, 8 * PAGE), 0);
        assert_eq!(munmap(a, len), 0);

        // What a JIT opens whole is committed as it is used.
        let rwx = RW | PROT_EXEC;
        let a = map(0, len, 0, anon, 0, 0);
        assert_eq!(mprotect(a, len, rwx), 0);
        assert_ne!(state_of(a), MEM_COMMIT);
        assert!(missing(a + PAGE), "the fault of the first use");
        put(a + PAGE, 5);
        assert_ne!(state_of(a + LAZY_STEP * 2), MEM_COMMIT);
        // The kernel writes to a buffer there without a fault.
        // SAFETY: opened just above.
        let buffer = unsafe { crate::mem::slice_mut(a + LAZY_STEP * 2, 1) };
        buffer[0] = 6;
        // Closed and opened again, it keeps what it had.
        assert_eq!(mprotect(a, len, 0), 0);
        assert_eq!(protection(a + PAGE), PAGE_NOACCESS);
        // The access may be repeated once, no more: the fault is the program's.
        missing(a + LAZY_STEP * 4);
        assert!(!missing(a + LAZY_STEP * 4));
        assert_ne!(state_of(a + LAZY_STEP * 4), MEM_COMMIT);
        assert_eq!(mprotect(a, len, rwx), 0);
        assert_eq!((byte(a + PAGE), byte(a + LAZY_STEP * 2)), (5, 6));
        let b = mremap(a, 2 * PAGE, 4 * PAGE, MREMAP_MAYMOVE, 0);
        assert!(b > 0, "mremap returned {b}");
        assert_eq!((byte(b as u64), byte(b as u64 + PAGE)), (0, 5));
        assert_eq!(munmap(b as u64, 4 * PAGE), 0);
        assert_eq!(munmap(a, len), 0);
    }

    #[test]
    fn moving_mremap_carries_private_pages() {
        let _root = Root::new("mmr");
        let fd = create("/m.bin", &vec![5u8; 3 * PAGE as usize]);
        let a = map(0, 2 * PAGE, RW, MAP_PRIVATE, fd, 0);
        // Occupies the next page, so there is no way to grow in place.
        let anon = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED;
        map(a + 2 * PAGE, PAGE, RW, anon, 0, 0);
        put(a + PAGE, 6);
        // Without MAYMOVE it does not change place (this is how musl measures the stack).
        assert_eq!(mremap(a, 2 * PAGE, 3 * PAGE, 0, 0), -ENOMEM);
        assert_eq!(mremap(a + 64 * PAGE, PAGE, 2 * PAGE, 1, 0), -EFAULT);
        let b = mremap(a, 2 * PAGE, 3 * PAGE, MREMAP_MAYMOVE, 0);
        assert!(b > 0 && b as u64 != a, "mremap returned {b}");
        let b = b as u64;
        assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (5, 6, 5));
        assert!(free_slot(a, 2 * PAGE));
        // MREMAP_FIXED takes it to the requested address, over whatever is there.
        let fixed = MREMAP_MAYMOVE | MREMAP_FIXED;
        assert_eq!(mremap(b, 3 * PAGE, 2 * PAGE, fixed, a), a as i64);
        assert_eq!((byte(a), byte(a + PAGE)), (5, 6));
        assert!(free_slot(b, 3 * PAGE));
        assert_eq!(munmap(a, 3 * PAGE), 0);
        files::close(fd);
    }

    #[test]
    fn disk_view_follows_file_size() {
        let root = Root::new("mmc");
        let host = root.0.join("grows.bin");
        let fd = create("/grows.bin", b"");
        // Empty file mapped at 1 MB: nothing is accessible yet.
        let a = map(0, 1 << 20, RW, MAP_SHARED, fd, 0);
        let check = |size: u64| {
            let end = size.next_multiple_of(PAGE);
            if size > 0 {
                assert!(accessible(a + end - PAGE), "size={size}");
            }
            assert!(!accessible(a + end), "size={size}");
        };
        check(0);
        // Grows by ftruncate and by write.
        assert_eq!(files::truncate(fd, 100), 0);
        check(100);
        put(a, 7);
        assert_eq!(files::pwrite(fd, 70_000, b"end"), Ok(3));
        check(70_003);
        assert_eq!((byte(a), byte(a + 70_000)), (7, b'e'));
        // Grows from outside the loader, within the same page and beyond it.
        {
            use std::os::windows::fs::FileExt;
            let h = std::fs::OpenOptions::new().write(true).open(&host).unwrap();
            h.seek_write(b"g", 70_100).unwrap();
            h.seek_write(b"h", 90_000).unwrap();
        }
        assert_eq!((byte(a + 70_100), byte(a + 90_000)), (b'g', b'h'));
        // mprotect crossing view and placeholder, kept when the file grows.
        assert_eq!(mprotect(a, 1 << 20, PROT_READ), 0);
        assert_eq!(files::truncate(fd, 200_000), 0);
        assert!(accessible(a + 150_000));
        assert_eq!(protection(a + 150_000), PAGE_READONLY);
        assert_eq!(mprotect(a, 1 << 20, RW), 0);
        put(a + 150_000, 8);
        // Cut with the view active (Windows would refuse without releasing it).
        assert_eq!(files::truncate(fd, 5000), 0);
        follow();
        check(5000);
        assert_eq!(std::fs::metadata(&host).unwrap().len(), 5000);
        assert_eq!((byte(a), byte(a + 4999)), (7, 0));
        // PUNCH_HOLE and MADV_REMOVE on the mapped file.
        put(a + 4097, 9);
        assert_eq!(files::fallocate(fd, 3, 4096, 904), 0);
        follow();
        assert_eq!((byte(a), byte(a + 4097)), (7, 0));
        assert_eq!(madvise(a, PAGE, MADV_REMOVE), 0);
        assert_eq!(byte(a), 0);
        // O_TRUNC through another open.
        let other = files::open("/grows.bin", O_RDWR | O_TRUNC);
        assert!(other >= 0, "open with O_TRUNC returned {other}");
        follow();
        check(0);
        assert_eq!(files::pwrite(fd, 0, b"again"), Ok(5));
        check(5);
        put(a, b'A');
        assert_eq!(msync(a, 1 << 20), 0);
        assert_eq!(std::fs::read(&host).unwrap(), b"Again");
        // The unmapped part does not come back when the file grows.
        assert_eq!(munmap(a + PAGE, PAGE), 0);
        assert_eq!(files::truncate(fd, 1 << 20), 0);
        assert!(!accessible(a + PAGE) && free_slot(a + PAGE, PAGE));
        assert!(accessible(a) && accessible(a + 2 * PAGE));
        assert_eq!(munmap(a, 1 << 20), 0);
        files::close(fd);
        files::close(other as u64);
    }

    #[test]
    fn cut_preserves_private_pages_still_in_the_file() {
        let _root = Root::new("mmt");
        for path in ["/c.bin", "/tmp/c.bin"] {
            let fd = create(path, &vec![4u8; 4 * PAGE as usize]);
            let a = map(0, 4 * PAGE, RW, MAP_PRIVATE, fd, 0);
            put(a, 1);
            put(a + 3 * PAGE, 3);
            assert_eq!(files::truncate(fd, 2 * PAGE), 0);
            follow();
            assert_eq!((byte(a), byte(a + PAGE)), (1, 4), "{path}");
            assert!(!accessible(a + 2 * PAGE));
            assert_eq!(files::truncate(fd, 4 * PAGE), 0);
            follow();
            // What went past the end was discarded, as on Linux.
            assert_eq!((byte(a), byte(a + 3 * PAGE)), (1, 0), "{path}");
            assert_eq!(munmap(a, 4 * PAGE), 0);
            files::close(fd);
        }
    }

    #[test]
    fn map_fixed_at_any_page() {
        let _root = Root::new("mmf");
        let anon = MAP_FIXED | MAP_ANONYMOUS | MAP_PRIVATE;
        let fixed = MAP_SHARED | MAP_FIXED;
        for path in ["/fixed.bin", "/tmp/fixed.bin"] {
            let fd = create(path, &vec![0u8; 3 * PAGE as usize]);
            let base = map(0, 16 * PAGE, RW, MAP_PRIVATE | MAP_ANONYMOUS, 0, 0);
            put(base, 1);
            put(base + 6 * PAGE, 3);
            // Two views of the same stretch on neighboring pages, with a 4 KB offset.
            for a in [base + PAGE, base + 2 * PAGE] {
                assert_eq!(map(a, PAGE, RW, fixed, fd, PAGE), a, "{path}");
            }
            put(base + PAGE + 5, 42);
            assert_eq!(byte(base + 2 * PAGE + 5), 42);
            let mut read = [0u8];
            assert_eq!(files::pread(fd, PAGE + 5, &mut read), Ok(1));
            assert_eq!(read[0], 42);
            assert_eq!((byte(base), byte(base + 6 * PAGE)), (1, 3));
            // mprotect crossing reservation, views and reservation.
            assert_eq!(mprotect(base, 16 * PAGE, PROT_READ), 0, "{path}");
            assert_eq!(mprotect(base, 16 * PAGE, RW), 0);
            // Anonymous over one of the views: becomes zeroed memory again.
            map(base + PAGE, PAGE, RW, anon, 0, 0);
            assert_eq!(byte(base + PAGE + 5), 0);
            put(base + PAGE + 5, 9);
            assert_eq!(byte(base + 2 * PAGE + 5), 42);
            // One anonymous page in the middle of a three-page view.
            map(base + 8 * PAGE, 3 * PAGE, RW, fixed, fd, 0);
            map(base + 9 * PAGE, PAGE, RW, anon, 0, 0);
            put(base + 8 * PAGE, 11);
            put(base + 9 * PAGE, 12);
            put(base + 10 * PAGE, 13);
            let mut pages = [0u8; 3];
            for (i, p) in pages.iter_mut().enumerate() {
                let mut one = [0u8];
                assert_eq!(files::pread(fd, i as u64 * PAGE, &mut one), Ok(1));
                *p = one[0];
            }
            assert_eq!(pages, [11, 0, 13], "{path}");
            // Anonymous crossing everything, and unmap.
            assert_eq!(map(base, 16 * PAGE, RW, anon, 0, 0), base);
            assert_eq!(byte(base + 2 * PAGE + 5), 0);
            assert_eq!(munmap(base, 16 * PAGE), 0);
            assert!(free_slot(base, 16 * PAGE));
            // Read-only on a read-only descriptor does not become writable; NOREPLACE does not overlap.
            let ro = PROT_READ;
            map(base + PAGE, PAGE, ro, fixed, fd, 0);
            let noreplace = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE;
            assert_eq!(mmap(base, 2 * PAGE, RW, noreplace, 0, 0), -EEXIST);
            assert_eq!(munmap(base + PAGE, PAGE), 0);
            files::close(fd);
        }
    }

    #[test]
    fn map_fixed_outside_the_arena() {
        let _root = Root::new("mmx");
        let anon = MAP_FIXED | MAP_ANONYMOUS | MAP_PRIVATE;
        // An address that Windows just showed to be free.
        // The other threads of the test process also allocate: if someone takes the address between
        // the release and the mmap, try another.
        let p = (0..32)
            .find_map(|_| {
                let a = section::reserve_placeholder(None, 4 * GRAN).unwrap();
                // SAFETY: releases the placeholder reserved on the line above.
                assert_ne!(unsafe { VirtualFree(a as *mut c_void, 0, MEM_RELEASE) }, 0);
                let p = a + GRAN + PAGE;
                if mmap(p, PAGE, RW, anon, 0, 0) != p as i64 {
                    return None;
                }
                put(p, 5);
                // The neighbor also has to remain free.
                if mmap(p + PAGE, 2 * GRAN, RW, anon, 0, 0) != (p + PAGE) as i64 {
                    assert_eq!(munmap(p, PAGE), 0);
                    return None;
                }
                Some(p)
            })
            .expect("no free address outside the arena");
        assert_eq!(byte(p), 5);
        assert_eq!(munmap(p, 2 * GRAN + PAGE), 0);
        assert_eq!(map(p, PAGE, RW, anon, 0, 0), p);
        assert_eq!(byte(p), 0);
        assert_eq!(munmap(p, PAGE), 0);
    }

    #[test]
    fn a_fixed_image_address_stays_free_for_the_next_program() {
        // Any other thread of the tests could take the address while it is free.
        if !crate::alone::alone("mm::tests::a_fixed_image_address_stays_free_for_the_next_program")
        {
            return;
        }
        let _root = Root::new("mmi");
        let anon = MAP_ANONYMOUS | MAP_PRIVATE;
        // As when a program linked at a fixed address execs another one.
        let at = (0..32)
            .find_map(|_| {
                let a = section::reserve_placeholder(None, 32 * GRAN).unwrap();
                // SAFETY: releases the placeholder reserved on the line above.
                assert_ne!(unsafe { VirtualFree(a as *mut c_void, 0, MEM_RELEASE) }, 0);
                reserve_fixed(a, GRAN).ok().map(|()| a)
            })
            .expect("no free address outside the arena");
        assert_eq!(munmap(at, GRAN), 0);
        // A mapping nobody placed does not take what was left there, so a larger image fits.
        let other = map(0, GRAN, RW, anon, 0, 0);
        assert!(other >= state(|st| st.heap_base), "0x{other:x}");
        assert_eq!(munmap(other, GRAN), 0);
        reserve_fixed(at, 2 * GRAN).expect("the address is free again");
        assert_eq!(munmap(at, 2 * GRAN), 0);
    }

    /// What malloc maps and unmaps all the time takes one call to Windows each way: the memory
    /// must still come zeroed, fault once gone and be cut, reprotected and replaced at any page.
    #[test]
    fn small_writable_mappings_come_and_go() {
        let _root = Root::new("mms");
        let anon = MAP_ANONYMOUS | MAP_PRIVATE;
        let committed = |a: u64| {
            let mut state = 0;
            section::regions(a, PAGE, |_, _, i| {
                state = i.State;
                Ok(())
            })
            .expect("query");
            state == MEM_COMMIT
        };
        let a = map(0, 4 * PAGE, RW, anon, 0, 0);
        for i in 0..4 {
            assert_eq!(byte(a + i * PAGE), 0);
            put(a + i * PAGE, 1 + i as u8);
        }
        // A hole in the middle: the sides keep what they had.
        assert_eq!(munmap(a + PAGE, 2 * PAGE), 0);
        assert!(!committed(a + PAGE) && !committed(a + 2 * PAGE));
        assert_eq!((byte(a), byte(a + 3 * PAGE)), (1, 4));
        // The hole filled by two mappings, then a fixed one across all the seams.
        let fixed = anon | MAP_FIXED;
        assert_eq!(map(a + PAGE, PAGE, RW, fixed, 0, 0), a + PAGE);
        assert_eq!(map(a + 2 * PAGE, PAGE, RW, fixed, 0, 0), a + 2 * PAGE);
        assert_eq!((byte(a + PAGE), byte(a + 2 * PAGE)), (0, 0));
        put(a + PAGE, 7);
        assert_eq!(map(a, 2 * PAGE, RW, fixed, 0, 0), a);
        assert_eq!((byte(a), byte(a + PAGE), byte(a + 3 * PAGE)), (0, 0, 4));
        assert_eq!(mprotect(a, 4 * PAGE, PROT_READ), 0);
        assert_eq!(byte(a + 3 * PAGE), 4);
        // One unmap over several mappings.
        assert_eq!(munmap(a, 4 * PAGE), 0);
        assert!((0..4).all(|i| !committed(a + i * PAGE)));
    }

    #[test]
    fn unmapped_address_can_be_reused() {
        let _root = Root::new("mme");
        let anon = MAP_ANONYMOUS | MAP_PRIVATE;
        let a = map(0, 3 * PAGE, RW, anon, 0, 0);
        put(a + PAGE, 1);
        assert_eq!(munmap(a, 3 * PAGE), 0);
        assert_eq!(map(0, 3 * PAGE, RW, anon, 0, 0), a);
        assert_eq!(byte(a + PAGE), 0);
        assert_eq!(munmap(a, 3 * PAGE), 0);
    }
}
