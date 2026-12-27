//! The memory cgroup of a container, run by the parent of the sandbox.
//!
//! * `--memory` is a hard working set maximum on every process, shared out so that the sum never
//!   passes the limit: the Windows memory manager enforces it, so the container can never have
//!   more physical memory than that. What goes over is trimmed to the page file, which is what a
//!   cgroup does with its swap.
//! * `--memory-swap` bounds resident plus swapped pages. Pages that were touched and trimmed are
//!   told apart from pages that were never touched, so committed but unused memory does not
//!   count, as on Linux. The data of `read`s is recorded by the process itself (`charge`), since
//!   Windows forgets a trimmed page of zeros. Above the bound the OOM killer ends the process with
//!   the highest badness with SIGKILL (`--oom-kill-disable` suspends it instead, until the limit
//!   is raised).
//! * `--memory-reservation` is a hard working set minimum and `mem_swappiness` the memory priority
//!   of the pages. Block I/O weights are shared out by the processes themselves (`blkio`).

use crate::charge::{Account, ENDS, EVENTS, Event, FREE, VIEWS, WHO};
use crate::ram::Known;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::offset_of;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, SetHandleInformation, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::IO::{
    CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED,
};
use windows_sys::Win32::System::JobObjects::{
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectAssociateCompletionPortInformation,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION,
    PAGE_EXECUTE_WRITECOPY, PAGE_READONLY, PAGE_WRITECOPY, VirtualQuery, VirtualQueryEx,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetMappedFileNameW, K32GetProcessImageFileNameW, K32GetProcessMemoryInfo,
    K32QueryWorkingSetEx, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
    PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, GetCurrentProcess,
    GetCurrentThread, INFINITE, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION,
    PROCESS_SET_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
    ProcessMemoryPriority, SetEvent, SetProcessInformation, SetThreadPriority, SetWaitableTimer,
    THREAD_PRIORITY_ABOVE_NORMAL, TIMER_ALL_ACCESS, TerminateProcess, WaitForMultipleObjects,
    WaitForSingleObject,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtGetWriteWatch(
        process: HANDLE,
        flags: u32,
        base: *const c_void,
        size: usize,
        addresses: *mut usize,
        count: *mut usize,
        granularity: *mut u32,
    ) -> i32;
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetProcessWorkingSetSizeEx(process: HANDLE, min: usize, max: usize, flags: u32) -> i32;
}

const HARDWS_MIN_ENABLE: u32 = 1;
const HARDWS_MIN_DISABLE: u32 = 2;
const HARDWS_MAX_ENABLE: u32 = 4;
const HARDWS_MAX_DISABLE: u32 = 8;
const MSG_EXIT_PROCESS: u32 = 7;
const MSG_ABNORMAL_EXIT_PROCESS: u32 = 8;
const PAGE: usize = 4096;
const WRITE_WATCH_FLAG_RESET: u32 = 1;
/// The smallest working set Windows accepts, and the room a hard maximum needs above it.
const MIN_WS: usize = 20 * PAGE;
const MAX_ABOVE_MIN: usize = 64 * PAGE;

/// Page faults between two looks that tell a process that needs memory from one at rest.
const HUNGRY: u32 = 16;

/// What a process has besides the loader's memory before its end is worth a look at every page.
const SMALL: usize = 4 << 20;

/// Time given to what a kill freed when Windows refused memory, before another one.
const AFTER_A_KILL: Duration = Duration::from_millis(100);

/// What the Job's per-process commit limit adds for the loader itself.
pub const SLACK: usize = 1 << 30;

/// The event the processes set to be heard at once; inheritable, made on the first call.
pub fn wake_event() -> HANDLE {
    static WAKE: OnceLock<usize> = OnceLock::new();
    *WAKE.get_or_init(|| {
        // SAFETY: an unnamed auto-reset event, never closed.
        unsafe {
            let h = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if !h.is_null() {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
            }
            h as usize
        }
    }) as HANDLE
}

#[repr(C)]
struct Ids {
    assigned: u32,
    listed: u32,
    ids: [usize; 4096],
}

/// What the container was given.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Cgroup {
    /// Bytes of physical memory, 0 for no limit.
    pub memory: usize,
    /// Bytes of physical memory plus swap, `None` for no limit.
    pub total: Option<usize>,
    pub reservation: usize,
    pub swappiness: Option<u8>,
    pub no_kill: bool,
    pub oom_score_adj: i64,
}

impl Cgroup {
    /// From the flat table of limits of the container.
    pub fn parse(kv: &BTreeMap<String, String>) -> Cgroup {
        let num = |k: &str| kv.get(k).and_then(|v| v.parse::<i64>().ok());
        let positive = |k: &str| num(k).filter(|v| *v > 0).map(|v| v as usize);
        let memory = positive("memory").unwrap_or(0);
        let total = match num("memswap") {
            Some(-1) => None,
            _ if memory == 0 => None,
            Some(s) if s > 0 => Some(s as usize),
            // Docker's default: as much swap as memory.
            _ => Some(memory.saturating_mul(2)),
        };
        Cgroup {
            memory,
            total,
            reservation: positive("reservation").unwrap_or(0),
            swappiness: num("swappiness")
                .filter(|s| (0..=100).contains(s))
                .map(|s| s as u8),
            no_kill: kv.get("oom_kill_disable").is_some_and(|v| v == "true"),
            oom_score_adj: num("oom_score_adj").unwrap_or(0),
        }
    }

    /// Nothing for the monitor to do.
    fn idle(&self) -> bool {
        self.memory == 0 && self.reservation == 0 && self.swappiness.is_none()
    }

    /// The memory priority of the pages: the more swappiness, the sooner they are paged out.
    fn memory_priority(&self) -> Option<u32> {
        self.swappiness.map(|s| 5 - u32::from(s) * 4 / 100)
    }
}

struct Process {
    handle: HANDLE,
    private: usize,
    shared: usize,
    /// Resident too, but of the loader and of Windows (`images`), and no charge.
    images: usize,
    /// When it was found, if the images of another one were known then.
    born: Option<Instant>,
    counted: Option<Counted>,
    commit: usize,
    shared_commit: usize,
    faults: u32,
    /// Those since the look before.
    new_faults: u32,
    /// Its count of refused commits, as last heard.
    refused: u64,
    /// Hard maximum in force, 0 for none.
    cap: usize,
    /// The lowest there was, 0 for none: past it, pages were out of the working set.
    lowest: usize,
    /// The minimum in force.
    floor: usize,
    /// Some of its pages may be out of the working set.
    trimmed: bool,
    /// The pages seen touched, a bit each, by groups of 64. A page of zeros that is trimmed
    /// goes back to looking never touched, and it is still charged.
    seen: BTreeMap<usize, u64>,
    /// Where the process records what it wrote and freed, the events read and those answered.
    account: usize,
    /// Our copy of the event that tells it `done` moved, null without one.
    ack: HANDLE,
    read: u64,
    answered: u64,
    /// The last look at every page, and the count of faults then.
    scanned: Option<(u32, Touched)>,
    /// The files in memory it had mapped then, as they were.
    files: BTreeMap<u64, Known>,
    /// What it was last told it may take, and one more.
    room: u64,
    /// The first process, whose program has ended: see `Account::leaving`.
    leaving: bool,
    suspended: bool,
}

impl Process {
    fn new(handle: HANDLE) -> Process {
        Process {
            handle,
            private: 0,
            shared: 0,
            images: 0,
            born: (MOST_OF_IMAGES.load(Relaxed) != 0).then(Instant::now),
            counted: None,
            commit: 0,
            shared_commit: 0,
            faults: 0,
            new_faults: 0,
            refused: 0,
            cap: 0,
            lowest: 0,
            floor: MIN_WS,
            trimmed: false,
            seen: BTreeMap::new(),
            account: 0,
            ack: std::ptr::null_mut(),
            read: 0,
            answered: 0,
            scanned: None,
            files: BTreeMap::new(),
            room: 0,
            leaving: false,
            suspended: false,
        }
    }

    /// What it has in physical memory, which is what its maximum bounds.
    fn resident(&self) -> usize {
        self.private + self.shared + self.images
    }

    /// Takes in what Windows counts now. False when the images were not counted again although
    /// they may be others: that is not done more than a fifth of the time, and less the longer
    /// they stay the same.
    fn count(&mut self, c: &PROCESS_MEMORY_COUNTERS_EX2) -> bool {
        /// Most processes end before this. What `fork` left in common makes them look large.
        const YOUNG: Duration = Duration::from_millis(20);
        /// A change that is not worth a count.
        const LITTLE: usize = 256 << 10;
        const LONGEST: Duration = Duration::from_millis(50);
        let shared = c.WorkingSetSize.saturating_sub(c.PrivateWorkingSetSize);
        let most = MOST_OF_IMAGES.load(Relaxed);
        let young = self.born.is_some_and(|at| at.elapsed() < YOUNG);
        let about = known_images(shared).or(young.then_some(shared.min(most)));
        let known = match &self.counted {
            _ if about.is_some() => {
                self.images = about.unwrap_or_default();
                true
            }
            // They are shared pages: with as many of those as before, they are the same.
            Some(last) if last.shared == shared => true,
            Some(last) if last.at.elapsed() < last.wait => {
                last.settled && shared <= last.shared + LITTLE
            }
            last => {
                let start = Instant::now();
                let now = images(self.handle);
                let settled = last.is_some() && now.abs_diff(self.images) < LITTLE;
                let wait = match last {
                    Some(last) if settled => (2 * last.wait).min(LONGEST),
                    _ => 4 * start.elapsed(),
                };
                self.images = now;
                self.counted = Some(Counted {
                    at: start,
                    wait,
                    shared,
                    settled,
                });
                true
            }
        };
        self.private = c.PrivateWorkingSetSize;
        self.shared = shared.saturating_sub(self.images);
        known
    }

    fn known_pages(&self) -> usize {
        bytes_of(&self.seen) / PAGE
    }

    /// Bytes of the tables that map what it touched: a page for each 512 of them, for each 512 of
    /// those, and so on, in the four levels of x86-64.
    fn page_tables(&self) -> usize {
        let mut tables = 1;
        for level in [9, 18, 27] {
            let mut last = None;
            for group in self.seen.keys().map(|g| g >> (level - 6)) {
                tables += usize::from(last != Some(group));
                last = Some(group);
            }
        }
        tables * PAGE
    }
}

/// The last count of the images of a process.
struct Counted {
    at: Instant,
    /// Until the next one.
    wait: Duration,
    /// The shared pages it had, in bytes.
    shared: usize,
    /// They were as many as in the count before.
    settled: bool,
}

/// Whether it is the host of a console, which Windows starts in the Job of who has one.
fn is_console(h: HANDLE) -> bool {
    let mut path = [0u16; 1024];
    // SAFETY: a buffer of the length passed.
    let n = unsafe { K32GetProcessImageFileNameW(h, path.as_mut_ptr(), path.len() as u32) };
    let path = String::from_utf16_lossy(&path[..n as usize]).to_lowercase();
    ["\\conhost.exe", "\\openconsole.exe"]
        .iter()
        .any(|name| path.ends_with(name))
}

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: opened when the process was added, closed only here.
        unsafe {
            CloseHandle(self.handle);
            if !self.ack.is_null() {
                CloseHandle(self.ack);
            }
        }
    }
}

fn counters(h: HANDLE) -> Option<PROCESS_MEMORY_COUNTERS_EX2> {
    // SAFETY: the counters carry their size.
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS_EX2 = std::mem::zeroed();
        c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        (K32GetProcessMemoryInfo(
            h,
            (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX2).cast::<PROCESS_MEMORY_COUNTERS>(),
            c.cb,
        ) != 0)
            .then_some(c)
    }
}

/// The resident bytes of the images of process `h`: the code of the loader and of the libraries of
/// Windows. No cgroup would charge them. They run the program as a kernel does, their pages are
/// the same ones for all the containers, and how many are resident is up to Windows and to how the
/// loader was built.
fn images(h: HANDLE) -> usize {
    /// Windows puts them above, all together.
    const LOWEST: usize = 0x7ff0_0000_0000;
    const BATCH: usize = 1024;
    // SAFETY: plain data.
    let mut pages: [PSAPI_WORKING_SET_EX_INFORMATION; BATCH] = unsafe { std::mem::zeroed() };
    let mut resident = 0;
    let mut look = |pages: &mut [PSAPI_WORKING_SET_EX_INFORMATION]| {
        // SAFETY: the array of the size passed.
        if unsafe { K32QueryWorkingSetEx(h, pages.as_mut_ptr().cast(), size_of_val(pages) as u32) }
            != 0
        {
            // SAFETY: the flags word of the union. Resident and shared: what was written to one is
            // a private page.
            let there = |v: u32| v & 1 != 0 && v & (1 << 15) != 0;
            resident += pages
                .iter()
                .filter(|p| there(unsafe { p.VirtualAttributes.Flags } as u32))
                .count();
        }
    };
    let (mut at, mut n) = (LOWEST, 0);
    loop {
        // SAFETY: plain data filled by the call.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: valid output of the size passed.
        if unsafe { VirtualQueryEx(h, at as *const c_void, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let base = m.BaseAddress as usize;
        at = base.saturating_add(m.RegionSize);
        if m.State != MEM_COMMIT || m.Type != MEM_IMAGE {
            continue;
        }
        for page in (base..at).step_by(PAGE) {
            pages[n].VirtualAddress = page as *mut c_void;
            n += 1;
            if n == BATCH {
                look(&mut pages);
                n = 0;
            }
        }
    }
    look(&mut pages[..n]);
    MOST_OF_IMAGES.fetch_max(resident * PAGE, Relaxed);
    resident * PAGE
}

/// The most a process had resident, without its images: of those, the most any had when they were
/// counted here. The processes of a container have the same ones, and Windows may have taken them
/// out of memory since the peak.
fn peak(c: &PROCESS_MEMORY_COUNTERS_EX2) -> usize {
    c.PeakWorkingSetSize
        .saturating_sub(MOST_OF_IMAGES.load(Relaxed))
}

static MOST_OF_IMAGES: AtomicUsize = AtomicUsize::new(0);

/// The images of a process with `shared` bytes of shared pages, when those are about what the images
/// of others were: counting them takes longer than all else that is looked at, and most processes
/// are small and short. `None`: they are to be counted.
fn known_images(shared: usize) -> Option<usize> {
    /// What the loader shares besides, and what is not worth a count.
    const ABOUT: usize = 1 << 20;
    let most = MOST_OF_IMAGES.load(Relaxed);
    (most != 0 && shared <= most + ABOUT).then_some(shared.min(most))
}

/// What Windows counts of the memory of one process, without its images.
#[derive(Clone, Copy, Default)]
pub struct Counts {
    pub private: usize,
    pub shared: usize,
    /// The most it had resident at once.
    pub peak: usize,
    pub faults: u64,
}

fn counts(h: HANDLE, c: &PROCESS_MEMORY_COUNTERS_EX2) -> Counts {
    let shared = c.WorkingSetSize.saturating_sub(c.PrivateWorkingSetSize);
    let images = known_images(shared).unwrap_or_else(|| images(h));
    Counts {
        private: c.PrivateWorkingSetSize,
        shared: shared.saturating_sub(images),
        peak: peak(c),
        faults: u64::from(c.PageFaultCount),
    }
}

/// Before a `fork`: the child knows how much the images are from here.
pub fn know_images() {
    if MOST_OF_IMAGES.load(Relaxed) == 0 {
        own();
    }
}

/// `(peak, page faults)` of this process.
pub fn own_peak() -> (usize, u64) {
    know_images();
    // SAFETY: the pseudo-handle needs no closing.
    let c = counters(unsafe { GetCurrentProcess() });
    c.map_or((0, 0), |c| (peak(&c), u64::from(c.PageFaultCount)))
}

/// The counts of this process, with its own images: it may have had fewer than the others, and what
/// is taken off a peak for them must not be of the program.
pub fn own_exactly() -> Counts {
    // SAFETY: the pseudo-handle needs no closing.
    let me = unsafe { GetCurrentProcess() };
    counters(me).map_or_else(Counts::default, |c| {
        let images = images(me);
        let shared = c.WorkingSetSize.saturating_sub(c.PrivateWorkingSetSize);
        Counts {
            private: c.PrivateWorkingSetSize,
            shared: shared.saturating_sub(images),
            peak: c.PeakWorkingSetSize.saturating_sub(images),
            faults: u64::from(c.PageFaultCount),
        }
    })
}

/// The counts of this process.
pub fn own() -> Counts {
    // SAFETY: the pseudo-handle needs no closing.
    let me = unsafe { GetCurrentProcess() };
    counters(me).map_or_else(Counts::default, |c| counts(me, &c))
}

/// The counts of process `pid`.
pub fn resident(pid: u32) -> Option<Counts> {
    // SAFETY: the handle is opened and closed here.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let c = counters(h).map(|c| counts(h, &c));
        CloseHandle(h);
        c
    }
}

/// What processes use together, as a cgroup counts it: private pages add up, shared ones once.
/// `peak` is the most one of them had, so the group had at least that.
pub fn together(pids: &[u32]) -> Counts {
    pids.iter()
        .filter_map(|&p| resident(p))
        .fold(Counts::default(), |a, p| Counts {
            private: a.private + p.private,
            shared: a.shared.max(p.shared),
            peak: a.peak.max(p.peak),
            faults: a.faults + p.faults,
        })
}

pub fn used(pids: &[u32]) -> usize {
    let all = together(pids);
    all.private + all.shared
}

/// What the killer says of a container, in the file `elfo-oom-ID` of its control folder.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Report {
    /// Processes killed.
    pub kills: u64,
    /// Bytes swapped out, now and at most.
    pub swap: usize,
    pub swap_peak: usize,
    /// The most bytes resident at once.
    pub peak: usize,
    /// Times something was to be killed (more than `kills` with `--oom-kill-disable`).
    pub ooms: u64,
    /// Looks at which memory had to go to swap for the limit to hold.
    pub reclaims: u64,
    /// Bytes besides what is resident and private and what was written to files in memory: shared,
    /// or out of the working sets.
    pub hidden: usize,
}

impl Report {
    fn text(&self) -> String {
        format!(
            "{} {} {} {} {} {} {}",
            self.kills, self.swap, self.swap_peak, self.peak, self.ooms, self.reclaims, self.hidden
        )
    }

    pub fn parse(text: &str) -> Report {
        let mut n = text
            .split_whitespace()
            .map(|v| v.parse::<u64>().unwrap_or(0));
        let mut next = || n.next().unwrap_or(0);
        Report {
            kills: next(),
            swap: next() as usize,
            swap_peak: next() as usize,
            peak: next() as usize,
            ooms: next(),
            reclaims: next(),
            hidden: next() as usize,
        }
    }

    /// Worth telling now: a kill, or a change of a MiB.
    fn far_from(&self, said: &Report) -> bool {
        let coarse = |r: &Report| (r.kills, r.ooms, r.swap >> 20, r.peak >> 20, r.hidden >> 20);
        coarse(self) != coarse(said)
    }
}

/// Writes a file of the control folder over what it had, all at once and with the same size: who
/// reads it meanwhile never finds it empty.
pub fn rewrite(file: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    let mut f = options
        .write(true)
        .create(true)
        .truncate(false)
        .open(file)?;
    f.write_all(format!("{text:<160}").as_bytes())
}

/// The pids of the processes of the Job.
pub fn members(job: HANDLE) -> Vec<u32> {
    let mut list = Box::new(Ids {
        assigned: 0,
        listed: 0,
        ids: [0; 4096],
    });
    // SAFETY: the buffer has the size passed; a longer list is cut short.
    unsafe {
        QueryInformationJobObject(
            job,
            JobObjectBasicProcessIdList,
            (&mut *list as *mut Ids).cast::<c_void>(),
            size_of::<Ids>() as u32,
            std::ptr::null_mut(),
        )
    };
    let count = (list.listed as usize).min(list.ids.len());
    list.ids[..count].iter().map(|&pid| pid as u32).collect()
}

/// Marks the pages of `[base, base + size)` written since the last look, when the range is
/// watched (`section::allocate_private`); any other range is refused and left as it is.
fn written(h: HANDLE, base: usize, size: usize, seen: &mut BTreeMap<usize, u64>) {
    let mut pages = [0usize; 512];
    loop {
        let (mut count, mut granularity) = (pages.len(), 0u32);
        // SAFETY: the array of the length passed; a bad range fails the call.
        let status = unsafe {
            NtGetWriteWatch(
                h,
                WRITE_WATCH_FLAG_RESET,
                base as *const c_void,
                size,
                pages.as_mut_ptr(),
                &mut count,
                &mut granularity,
            )
        };
        if status < 0 {
            return;
        }
        for &page in &pages[..count] {
            mark(seen, page as u64, PAGE as u64, true);
        }
        if count < pages.len() {
            return;
        }
    }
}

/// Bits of pages, by groups of 64.
type Pages = BTreeMap<usize, u64>;

fn bytes_of(pages: &Pages) -> usize {
    pages
        .values()
        .map(|g| g.count_ones() as usize)
        .sum::<usize>()
        * PAGE
}

fn add_pages(to: &mut Pages, from: &Pages) {
    for (&group, bits) in from {
        *to.entry(group).or_default() |= bits;
    }
}

/// Memory of one process that was touched, resident or paged out: what a cgroup charges.
#[derive(Clone, Debug, Default, PartialEq)]
struct Touched {
    private: usize,
    /// What `fork` left in common, and shared memory nothing is known of: where it is, which is the same
    /// in all the processes that have it.
    common: Pages,
    /// Of files in memory that are not cache: the pages of each file.
    files: BTreeMap<u64, Pages>,
}

impl Touched {
    fn shared(&self) -> usize {
        bytes_of(&self.common) + self.files.values().map(bytes_of).sum::<usize>()
    }
}

/// A process, and its private and shared bytes.
type Charge = (u32, usize, usize);

/// What a process has mapped, to share, of a file in memory (`charge::View`): where, how many bytes,
/// the file (0: cache), where in it, and the same place in a section of the process.
type View = [u64; 6];

/// What was touched of process `h`. The pages of files are not in it: Linux takes them back
/// instead of killing for them. Those are the images, the files of the host and, among what the
/// container has in memory, the files of its root (`section::CACHE` and some of `mapped`); what a
/// private mapping of one of them changed is the process's. Nor are the views through which the
/// loader writes to the other files in memory (`section::FILES`): the process tells of what it
/// wrote.
fn touched(h: HANDLE, seen: &mut Pages, mapped: impl Fn() -> Vec<View>) -> Touched {
    let among = |all: &[View], base: usize| {
        all.iter()
            .find(|v| (v[0]..v[0] + v[1]).contains(&(base as u64)))
            .copied()
    };
    let known = mapped();
    // The views counted: where they are, and the private bytes.
    let mut views = Vec::new();
    const BATCH: usize = 4096;
    let mut all = Touched::default();
    // What is no longer committed drops out of the set.
    let mut old = std::mem::take(seen);
    let mut at = 0usize;
    let mut pages: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = Vec::with_capacity(BATCH);
    loop {
        // SAFETY: plain data filled by the call.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: valid output of the size passed.
        let got = unsafe { VirtualQueryEx(h, at as *const c_void, &mut m, size_of_val(&m)) };
        if got == 0 {
            break;
        }
        let base = m.BaseAddress as usize;
        at = base.saturating_add(m.RegionSize);
        if m.State != MEM_COMMIT {
            continue;
        }
        let of_loader = [crate::section::CACHE, crate::section::FILES];
        if m.Type == MEM_MAPPED && of_loader.iter().any(|r| r.contains(&(base as u64))) {
            continue;
        }
        let view = (m.Type == MEM_MAPPED)
            .then(|| among(&known, base))
            .flatten();
        if view.is_some_and(|v| v[2] == 0) {
            continue;
        }
        let copies = [PAGE_WRITECOPY, PAGE_EXECUTE_WRITECOPY];
        let private_view = m.Type == MEM_MAPPED && copies.contains(&m.AllocationProtect);
        // Windows shows a page of such a view that was not written with the protection it had.
        if private_view && copies.contains(&m.Protect) {
            continue;
        }
        // A mapped section without a file is shared anonymous memory (tmpfs, /dev/shm).
        let anonymous = view.is_some()
            || m.Type == MEM_MAPPED && {
                let mut name = [0u16; 512];
                // SAFETY: buffer of the length passed.
                unsafe { K32GetMappedFileNameW(h, m.BaseAddress, name.as_mut_ptr(), 512) == 0 }
            };
        if m.Type != MEM_PRIVATE && !anonymous {
            continue;
        }
        if m.Type == MEM_PRIVATE {
            written(h, base, m.RegionSize, &mut old);
        }
        let before = all.private;
        // Of the file, or of the addresses.
        let mut shared = Pages::new();
        let from = view.map_or(0, |v| {
            (v[3] as usize / PAGE).wrapping_sub(v[0] as usize / PAGE)
        });
        let mut next = base;
        while next < at {
            pages.clear();
            while next < at && pages.len() < BATCH {
                // SAFETY: plain data.
                let mut p: PSAPI_WORKING_SET_EX_INFORMATION = unsafe { std::mem::zeroed() };
                p.VirtualAddress = next as *mut c_void;
                pages.push(p);
                next += PAGE;
            }
            let bytes = (pages.len() * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32;
            // SAFETY: the array of the size passed.
            if unsafe { K32QueryWorkingSetEx(h, pages.as_mut_ptr().cast(), bytes) } == 0 {
                break;
            }
            for p in &pages {
                // SAFETY: the flags word of the union.
                let v = unsafe { p.VirtualAttributes.Flags };
                let valid = v & 1 != 0;
                let common = v & (1 << 15) != 0;
                if private_view && common {
                    continue;
                }
                // Invalid pages say where they are: 0 is nowhere (never touched).
                let location = (v >> 22) & 3;
                let page = p.VirtualAddress as usize / PAGE;
                let (group, bit) = (page / 64, 1u64 << (page % 64));
                let before = old.get(&group).is_some_and(|g| g & bit != 0);
                if !valid && location == 0 && !before {
                    continue;
                }
                *seen.entry(group).or_default() |= bit;
                if !private_view && (anonymous || common) {
                    let page = page.wrapping_add(from);
                    *shared.entry(page / 64).or_default() |= 1 << (page % 64);
                } else {
                    all.private += PAGE;
                }
            }
        }
        match view {
            Some(v) => add_pages(all.files.entry(v[2]).or_default(), &shared),
            None => add_pages(&mut all.common, &shared),
        }
        if m.Type == MEM_MAPPED && view.is_none() {
            views.push((base, m.RegionSize, all.private - before));
        }
    }
    // The program runs meanwhile: it may have mapped a file, and touched it, since `known`.
    if !views.is_empty() {
        let now = mapped();
        for (base, size, own) in views {
            if among(&now, base).is_some_and(|v| v[2] == 0) {
                all.private -= own;
                mark(&mut all.common, base as u64, size as u64, false);
                mark(seen, base as u64, size as u64, false);
            }
        }
    }
    all
}

/// Of shared memory Windows only tells the pages in the working set: one that was trimmed looks like
/// one never touched. What is in them tells: the pages of view `v` of `process` that are not in
/// `seen` and hold something are added to it, and to `all`. Read through a view of this process, so
/// that what is read is not put in the memory of that one.
fn read_unseen(process: HANDLE, v: &View, all: &mut Touched, seen: &mut Pages) {
    const WINDOW: u64 = 1 << 20;
    let [addr, len, file, off, section, at] = *v;
    let there = |seen: &Pages, page: usize| {
        seen.get(&(page / 64))
            .is_some_and(|g| g >> (page % 64) & 1 != 0)
    };
    if file == 0 {
        return;
    }
    let mut pages = Vec::new();
    let of_file = all.files.entry(file).or_default();
    for i in 0..len as usize / PAGE {
        let own = addr as usize / PAGE + i;
        if !there(seen, own) && !there(of_file, off as usize / PAGE + i) {
            pages.push(i);
        }
    }
    let Some(section) = (!pages.is_empty())
        .then(|| crate::section::Section::of(process, section))
        .flatten()
    else {
        return;
    };
    let place = |i: usize| at + (i * PAGE) as u64;
    for some in pages.chunk_by(|&a, &b| place(a) / WINDOW == place(b) / WINDOW) {
        let (start, end) = (place(some[0]), place(some[some.len() - 1] + 1));
        let Ok(view) = crate::section::map(&section, start, end - start, PAGE_READONLY, None)
        else {
            continue;
        };
        // What was asked of last: until where, and whether there is memory.
        let (mut until, mut committed) = (0, false);
        for &i in some {
            let here = (view.user + place(i) - start) as usize;
            if here >= until {
                // SAFETY: plain data, filled by the call.
                let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: valid output of the size passed.
                unsafe { VirtualQuery(here as *const c_void, &mut m, size_of_val(&m)) };
                (until, committed) = (m.BaseAddress as usize + m.RegionSize, m.State == MEM_COMMIT);
            }
            // SAFETY: a committed page of the view, which others may write meanwhile.
            let word = |w: usize| unsafe { (here as *const u64).add(w).read_volatile() };
            if committed && (0..PAGE / 8).any(|w| word(w) != 0) {
                mark(seen, addr + (i * PAGE) as u64, PAGE as u64, true);
                mark(of_file, off + (i * PAGE) as u64, PAGE as u64, true);
            }
        }
        crate::section::unmap(view.base);
    }
}

/// Marks (or forgets) the pages of `[addr, addr + len)` as touched.
fn mark(seen: &mut BTreeMap<usize, u64>, addr: u64, len: u64, on: bool) {
    let (mut page, end) = (
        addr as usize / PAGE,
        (addr as usize).saturating_add(len as usize).div_ceil(PAGE),
    );
    while page < end {
        let next = (page / 64 + 1) * 64;
        let count = next.min(end) - page;
        let bits = (u64::MAX >> (64 - count)) << (page % 64);
        if on {
            *seen.entry(page / 64).or_default() |= bits;
        } else if let Some(g) = seen.get_mut(&(page / 64)) {
            *g &= !bits;
        }
        page = next;
    }
}

fn read_u64(h: HANDLE, at: usize) -> Option<u64> {
    let mut v = 0u64;
    // SAFETY: eight bytes into a local; an address that is not readable fails the call.
    let ok = unsafe {
        ReadProcessMemory(
            h,
            at as *const c_void,
            (&raw mut v).cast(),
            8,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(v)
}

/// The files in memory the process has mapped to share.
fn views(process: HANDLE, account: usize) -> Vec<View> {
    if account == 0 {
        return Vec::new();
    }
    let n = read_u64(process, account + offset_of!(Account, views)).unwrap_or(0) as usize;
    let mut all = vec![[0u64; 6]; n.min(VIEWS)];
    // SAFETY: integers, as `charge::View` is, into an array of the size passed.
    let ok = unsafe {
        ReadProcessMemory(
            process,
            (account + offset_of!(Account, mapped)) as *const c_void,
            all.as_mut_ptr().cast(),
            size_of_val(&all[..]),
            std::ptr::null_mut(),
        )
    };
    all.retain(|v| ok != 0 && v[0] != 0);
    all
}

/// What the process last said was written to files in memory, and when.
fn said_of_files(p: &Process) -> Option<(usize, u64)> {
    let read = |field| read_u64(p.handle, p.account + field);
    let at = read(offset_of!(Account, files_at)).filter(|&at| at != 0)?;
    let bytes = read(offset_of!(Account, files))? as usize;
    // Not one changed in between.
    (read(offset_of!(Account, files_at)) == Some(at)).then_some((bytes, at))
}

/// Of the pages of a file that were touched, the bytes in those no system call wrote to.
fn only_touched(h: HANDLE, file: u64, known: &Known, pages: &Pages) -> usize {
    let mut only = pages.clone();
    if known.written != 0 {
        for (at, len) in
            crate::ram::written_in(file, |from, to, bytes| read_into(h, from, to, bytes))
        {
            mark(&mut only, at, len, false);
        }
    }
    bytes_of(&only)
}

fn read_into(h: HANDLE, from: u64, to: *mut c_void, bytes: usize) -> bool {
    // SAFETY: the caller has `bytes` at `to`; an address that is not readable fails the call.
    unsafe { ReadProcessMemory(h, from as *const c_void, to, bytes, std::ptr::null_mut()) != 0 }
}

/// The file in memory at `at`, `None` when it is gone.
fn known_file(h: HANDLE, at: u64) -> Option<Known> {
    let mut known = Known::default();
    let ok = read_into(h, at, (&raw mut known).cast(), size_of::<Known>());
    (ok && known.ino != 0).then_some(known)
}

fn write_u64(h: HANDLE, at: usize, v: u64) {
    // SAFETY: eight bytes of a local; an address that is not writable fails the call.
    unsafe {
        WriteProcessMemory(
            h,
            at as *const c_void,
            (&raw const v).cast(),
            8,
            std::ptr::null_mut(),
        )
    };
}

/// Where the process keeps its record. A forked child has it where its parent does (`known`, the
/// last one found), and says it is there by its own pid; others write it in a file.
fn account(pid: u32, h: HANDLE, known: usize, folder: Option<&std::path::Path>) -> Option<usize> {
    if known != 0 {
        match read_u64(h, known + offset_of!(Account, owner)) {
            Some(owner) if owner == u64::from(pid) => return Some(known),
            // Still its parent's: a child that has not said so yet.
            Some(1..) => return None,
            _ => {}
        }
    }
    let file = folder?.join(format!("elfo-account-{pid}"));
    std::fs::read_to_string(file).ok()?.parse().ok()
}

/// Reads what the process recorded since the last look. `Some(true)`: it waits at a point where
/// a charge would be lost, so its pages must be looked at now. `why` gets what is lost, if anything
/// (`LOSES`, `ENDS`).
fn drain(
    pid: u32,
    p: &mut Process,
    limited: bool,
    folder: Option<&std::path::Path>,
    known: &mut usize,
    why: &mut u64,
) -> Option<bool> {
    if p.account == 0 {
        p.account = account(pid, p.handle, *known, folder)?;
        *known = p.account;
        p.read = read_u64(p.handle, p.account + offset_of!(Account, done))?;
        p.answered = p.read;
        let ack = read_u64(p.handle, p.account + offset_of!(Account, ack))?;
        if p.ack.is_null() && ack != 0 {
            // SAFETY: duplicates a handle of the process into ours, closed by `Process::drop`;
            // a value that is not a handle there fails the call.
            unsafe {
                DuplicateHandle(
                    p.handle,
                    ack as HANDLE,
                    GetCurrentProcess(),
                    &mut p.ack,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
        }
        // What `update` changed since the process started.
        write_u64(
            p.handle,
            p.account + offset_of!(Account, on),
            u64::from(limited),
        );
    }
    let seq = read_u64(p.handle, p.account + offset_of!(Account, seq))?;
    if seq <= p.read {
        return None;
    }
    let mut urgent = false;
    let mut events = [const { [0u64; 2] }; 64];
    // The ring holds no more than `EVENTS`: the writer waits instead of passing the reader.
    let mut i = p.read.max(seq.saturating_sub(EVENTS as u64));
    while i < seq {
        // As many as fit, up to where the ring turns.
        let at = i as usize % EVENTS;
        let count = events.len().min(EVENTS - at).min((seq - i) as usize);
        // SAFETY: `count` events of two integers into an array at least as long.
        let ok = unsafe {
            ReadProcessMemory(
                p.handle,
                (p.account + offset_of!(Account, events) + at * size_of::<Event>())
                    as *const c_void,
                events.as_mut_ptr().cast(),
                count * size_of::<Event>(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        for &[addr, len] in &events[..count] {
            match len {
                0 => {
                    urgent = true;
                    *why = addr.max(*why);
                }
                l if l & FREE != 0 => mark(&mut p.seen, addr, l & !FREE, false),
                l => mark(&mut p.seen, addr, l, true),
            }
        }
        i += count as u64;
    }
    p.read = seq;
    p.trimmed |= limited;
    p.scanned = None;
    Some(urgent)
}

/// The maximum of each process, given `(resident bytes, hungry)`: a hungry one fills its maximum
/// and faults. The sum stays within `limit`.
///
/// Linux takes pages from whoever has not used them, whichever process has them. A maximum in
/// proportion to what each one has would keep a small process small for ever once the limit is
/// reached: it could only page itself out. So room for the hungry comes from those at rest and, when
/// there are not enough of them, from the hungry that have more than an equal part.
fn shares(limit: usize, all: &[(usize, bool)]) -> Vec<usize> {
    let part = |of: usize, x: usize, y: usize| (of as u128 * x as u128 / y.max(1) as u128) as usize;
    let sum: usize = all.iter().map(|p| p.0).sum();
    let sizes: Vec<usize> = all
        .iter()
        .map(|p| part(p.0, limit, sum.max(limit)))
        .collect();
    let free = limit - sizes.iter().sum::<usize>().min(limit);
    let n = all.len().max(1);
    let give = limit / 16;
    let even = || sizes.iter().map(|s| s + free / n).collect();
    if free >= give || !all.iter().any(|p| p.1) {
        return even();
    }
    let need = give - free;
    let resting: usize = (0..all.len())
        .filter(|&i| !all[i].1)
        .map(|i| sizes[i])
        .sum();
    let gives = |i: usize| !all[i].1 || resting < 2 * need && sizes[i] > limit / n;
    let from: usize = (0..all.len()).filter(|&i| gives(i)).map(|i| sizes[i]).sum();
    let takers = (0..all.len()).filter(|&i| !gives(i)).count();
    if takers == 0 || from < need {
        return even();
    }
    (0..all.len())
        .map(|i| match gives(i) {
            true => sizes[i] - part(need, sizes[i], from),
            false => sizes[i] + give / takers,
        })
        .collect()
}

/// How long a kill waits for the memory of the one before: on Linux the reaper tries ten times
/// (`MAX_OOM_REAP_RETRIES`), a tenth of a second apart, and then another process may go.
const REAP: Duration = Duration::from_secs(1);

struct Monitor {
    job: HANDLE,
    /// The last kill of `rescue`.
    rescued: Option<Instant>,
    port: HANDLE,
    group: Cgroup,
    processes: BTreeMap<u32, Process>,
    /// The control folder of the container, where its processes and `update` write.
    folder: Option<PathBuf>,
    /// Where the last record was found, 0 before the first.
    known: usize,
    id: u32,
    stamp: Option<SystemTime>,
    rebalance: bool,
    scan_after: Instant,
    /// Not before this, a look only for the peak.
    peak_after: Instant,
    now: Report,
    /// After a kill, what was still charged: tmpfs pages outlive their writer, and only new
    /// charges kill again, as on Linux.
    held: usize,
    /// The last process killed, the files in memory it had mapped, and when: see [`Monitor::reaping`].
    reaped: Option<(u32, Vec<u64>, Instant)>,
    reported: Report,
    /// Looks in a row at which nothing moved: the pause grows while they pile up.
    calm: u32,
    /// What was written to files in memory, and when a process said so.
    written: (usize, u64),
    /// Pages of files in memory that programs touched, and how many bytes of them no system call wrote.
    /// They last as the file does, whoever has it mapped.
    files: BTreeMap<u64, (Known, Pages, usize)>,
    /// What each process may take before the container reaches its bound.
    room: usize,
    /// The next look is at every page: somebody waits to give back memory.
    whole: bool,
    /// What the last look at every page said, and the processes and the most there could be then.
    looked: Option<((usize, usize), Vec<Charge>, usize)>,
    /// Processes of Windows in the Job (the console's), which are no part of the container.
    strangers: Vec<u32>,
    /// What the processes held and recorded at the last look.
    last: (usize, u64, usize),
}

impl Monitor {
    fn new(job: HANDLE, port: HANDLE, group: Cgroup, id: u32, folder: Option<PathBuf>) -> Monitor {
        Monitor {
            job,
            rescued: None,
            port,
            group,
            processes: BTreeMap::new(),
            folder,
            known: 0,
            id,
            stamp: None,
            rebalance: true,
            scan_after: Instant::now(),
            peak_after: Instant::now(),
            now: Report::default(),
            held: 0,
            reaped: None,
            reported: Report::default(),
            calm: 0,
            written: (0, 0),
            files: BTreeMap::new(),
            room: 0,
            whole: false,
            looked: None,
            strangers: Vec::new(),
            last: (0, 0, 0),
        }
    }

    /// Follows the processes of the Job.
    fn look(&mut self) {
        let now = members(self.job);
        let mut peak = self.now.peak;
        self.processes.retain(|pid, p| {
            let stays = now.contains(pid);
            // What it had between two looks: the handle still tells.
            if !stays && let Some(c) = counters(p.handle) {
                peak = peak.max(self::peak(&c));
            }
            stays
        });
        self.strangers.retain(|pid| now.contains(pid));
        for pid in now {
            if self.processes.contains_key(&pid) || self.strangers.contains(&pid) {
                continue;
            }
            let access = PROCESS_QUERY_INFORMATION
                | PROCESS_VM_READ
                | PROCESS_VM_WRITE
                | PROCESS_VM_OPERATION
                | PROCESS_SET_QUOTA
                | PROCESS_SET_INFORMATION
                | PROCESS_TERMINATE
                | PROCESS_SUSPEND_RESUME
                // The end of one killed is waited for.
                | PROCESS_SYNCHRONIZE
                | PROCESS_DUP_HANDLE;
            // SAFETY: closed by `Process::drop`.
            let handle = unsafe { OpenProcess(access, 0, pid) };
            if handle.is_null() {
                continue;
            }
            // Not one to kill, nor to count: it only holds the files.
            if !crate::section::has_threads(handle) {
                // SAFETY: opened above.
                unsafe { CloseHandle(handle) };
                continue;
            }
            if is_console(handle) {
                self.strangers.push(pid);
                // SAFETY: opened above.
                unsafe { CloseHandle(handle) };
                continue;
            }
            self.priorities(handle);
            self.processes.insert(pid, Process::new(handle));
            self.rebalance = true;
        }
        let mut known = true;
        for p in self.processes.values_mut() {
            let Some(c) = counters(p.handle) else {
                continue;
            };
            // The peak stays: what may be of the images waits for the next look.
            if p.count(&c) {
                peak = peak.max(self::peak(&c));
            } else {
                known = false;
            }
            // It reached a maximum it had, also one that `share` has raised since.
            p.trimmed |= p.lowest != 0 && c.PeakWorkingSetSize + p.lowest / 8 >= p.lowest;
            p.commit = c.PrivateUsage;
            p.shared_commit = c.SharedCommitUsage as usize;
            p.new_faults = c.PageFaultCount.wrapping_sub(p.faults);
            p.faults = c.PageFaultCount;
        }
        let private: usize = self.processes.values().map(|p| p.private).sum();
        let shared = self.processes.values().map(|p| p.shared).max().unwrap_or(0);
        // While the limit is shared out again they have a little more than it.
        let most = match self.group.memory {
            0 => usize::MAX,
            limit => limit,
        };
        let all = if known { private + shared } else { 0 };
        self.now.peak = self.now.peak.max(peak.max(all).min(most));
    }

    fn priorities(&self, h: HANDLE) {
        if let Some(m) = self.group.memory_priority() {
            // SAFETY: MEMORY_PRIORITY_INFORMATION is one u32.
            unsafe {
                SetProcessInformation(h, ProcessMemoryPriority, (&raw const m).cast(), 4);
            }
        }
    }

    /// Shares the limit (and the reservation) out: the sum of the maxima never passes it.
    fn share(&mut self) {
        let limit = self.group.memory;
        let reserve = self.group.reservation;
        if limit == 0 && reserve == 0 {
            return;
        }
        let n = self.processes.len();
        if n == 0 {
            return;
        }
        let all: usize = self.processes.values().map(Process::resident).sum();
        // Nothing to move while no process is close to its own part.
        let near = self
            .processes
            .values()
            .any(|p| p.cap != 0 && p.resident() + p.cap / 8 >= p.cap);
        if !self.rebalance && !(near && n > 1) {
            return;
        }
        self.rebalance = false;
        let sizes: Vec<(usize, bool)> = self
            .processes
            .values()
            .map(|p| {
                let ws = p.resident();
                let full = p.cap == 0 || ws + p.cap / 8 >= p.cap;
                (ws, full && p.new_faults >= HUNGRY)
            })
            .collect();
        let caps = match limit {
            0 => vec![0; n],
            _ => shares(limit, &sizes),
        };
        let mut wanted: Vec<(u32, usize, usize)> = self
            .processes
            .keys()
            .zip(sizes.iter().zip(caps))
            .map(|(&pid, (&(ws, _), cap))| {
                let floor = match reserve {
                    0 => MIN_WS,
                    r => ((ws as u128 * r as u128 / all.max(1) as u128) as usize).max(MIN_WS),
                };
                (pid, cap, floor)
            })
            .collect();
        // Those that shrink first, so that the sum stays under the limit all along.
        wanted.sort_by_key(|&(pid, cap, _)| cap > self.processes[&pid].cap);
        for (pid, cap, floor) in wanted {
            let Some(p) = self.processes.get_mut(&pid) else {
                continue;
            };
            let floor = if cap == 0 {
                floor
            } else {
                floor.min(cap.saturating_sub(MAX_ABOVE_MIN)).max(MIN_WS)
            };
            let max = match cap {
                0 => (floor * 2).max(1 << 30),
                c => c.max(floor + MAX_ABOVE_MIN),
            };
            if p.cap == if cap == 0 { 0 } else { max } && p.floor == floor {
                continue;
            }
            let flags = if reserve == 0 {
                HARDWS_MIN_DISABLE
            } else {
                HARDWS_MIN_ENABLE
            } | if cap == 0 {
                HARDWS_MAX_DISABLE
            } else {
                HARDWS_MAX_ENABLE
            };
            // SAFETY: a handle with the right to set the quota.
            if unsafe { SetProcessWorkingSetSizeEx(p.handle, floor, max, flags) } != 0 {
                p.cap = if cap == 0 { 0 } else { max };
                // What it had beyond that is still charged.
                p.trimmed |= p.cap != 0 && p.resident() > p.cap;
                if p.cap != 0 && (p.lowest == 0 || p.cap < p.lowest) {
                    p.lowest = p.cap;
                }
                p.floor = floor;
            }
        }
    }

    /// Takes the maxima away (the limit was removed by `update`).
    fn release(&mut self) {
        for p in self.processes.values_mut() {
            if p.cap != 0 || p.floor != MIN_WS {
                // SAFETY: as in `share`.
                unsafe {
                    SetProcessWorkingSetSizeEx(
                        p.handle,
                        MIN_WS,
                        1 << 30,
                        HARDWS_MIN_DISABLE | HARDWS_MAX_DISABLE,
                    )
                };
                (p.cap, p.floor) = (0, MIN_WS);
            }
        }
    }

    /// Takes in what the processes recorded.
    fn hear(&mut self) {
        let limited = self.group.memory != 0;
        let mut losing = Vec::new();
        for (&pid, p) in &mut self.processes {
            let folder = self.folder.as_deref();
            let mut why = 0;
            let read = p.read;
            if drain(pid, p, limited, folder, &mut self.known, &mut why) == Some(true) {
                self.scan_after = Instant::now();
            }
            if p.read != read
                && let Some(said) = said_of_files(p).filter(|said| said.1 > self.written.1)
            {
                self.written = said;
            }
            if why != 0 {
                let who = match (why >> WHO) as u32 {
                    0 => pid,
                    other => other,
                };
                losing.push((who, why & ENDS != 0));
            }
        }
        for (pid, ends) in losing {
            self.highest(pid, ends);
        }
    }

    /// Process `pid` waits before memory is given back: its own, or all it has. What it had counts
    /// for `memory.peak` also where nothing resident tells of it: its part of the limit kept
    /// it out of the working set, or it adds to the shared memory of others.
    fn highest(&mut self, pid: u32, ends: bool) {
        // A program that frees in a loop is not looked at more than a tenth of the time.
        if !ends && Instant::now() < self.peak_after {
            return;
        }
        let Some(p) = self.processes.get(&pid) else {
            return;
        };
        let Some(c) = counters(p.handle) else {
            return;
        };
        let resident = p.lowest == 0 || c.PeakWorkingSetSize + p.lowest / 8 < p.lowest;
        // Another program's worth of the loader is not worth a look.
        let small = p.private + p.shared.saturating_sub(self.least_shared()) < SMALL;
        if resident && (small && self.written.0 < SMALL) {
            return;
        }
        let most = self.at_most() + c.PrivateUsage.saturating_sub(p.private);
        if most.min(self.group.memory) > self.now.peak + (1 << 20) {
            self.whole = true;
        }
    }

    /// The shared memory all the processes have, which is the loader's.
    fn least_shared(&self) -> usize {
        self.processes.values().map(|p| p.shared).min().unwrap_or(0)
    }

    /// No less than what the container has resident, with what was written to files in memory.
    fn at_most(&self) -> usize {
        let least = self.least_shared();
        let each = self
            .processes
            .values()
            .map(|p| p.private + p.shared - least);
        least + each.sum::<usize>() + self.written.0
    }

    /// Lets go on the processes whose records are accounted.
    fn answer(&mut self) {
        for p in self.processes.values_mut().filter(|p| p.account != 0) {
            let room = self.room as u64 + 1;
            // Each eighth of a MiB, but always when there is none.
            if room == p.room || room > 1 && room.abs_diff(p.room) < 128 << 10 {
                continue;
            }
            write_u64(p.handle, p.account + offset_of!(Account, room), room);
            p.room = room;
        }
        for p in self.processes.values_mut().filter(|p| p.read > p.answered) {
            write_u64(p.handle, p.account + offset_of!(Account, done), p.read);
            p.answered = p.read;
            if !p.ack.is_null() {
                // SAFETY: our copy of its event.
                unsafe { SetEvent(p.ack) };
            }
        }
    }

    /// Resident plus swapped bytes of each process, and those that all share. `None` when it is too soon to look again. What is resident is enough while nothing
    /// says that there is more than `bound`.
    fn charged(&mut self, bound: usize) -> Option<(Vec<Charge>, usize)> {
        let most_shared = self.processes.values().map(|p| p.shared).max().unwrap_or(0);
        let committed: usize = self.processes.values().map(|p| p.commit).sum();
        for p in self.processes.values_mut() {
            p.trimmed |= p.cap != 0 && p.resident() + p.cap / 8 >= p.cap;
        }
        for p in self.processes.values_mut().filter(|p| p.account != 0) {
            let at = p.account + offset_of!(Account, leaving);
            p.leaving = read_u64(p.handle, at).is_some_and(|v| v != 0);
        }
        let trimmed = self.processes.values().any(|p| p.trimmed);
        // Below the memory limit even with everything committed touched: nothing can be swapped
        // out past it, so there is nothing to look for, resident or not.
        let shared_commit = self
            .processes
            .values()
            .map(|p| p.shared_commit)
            .sum::<usize>();
        let ceiling = committed.saturating_add(shared_commit.max(most_shared));
        let low = bound.min(self.group.memory);
        let most = self.at_most();
        let rests = most <= low && (ceiling + self.written.0 <= low || !trimmed);
        let mut whole = std::mem::take(&mut self.whole);
        // Resident pages of several files, or of one and of what was written to it, are told apart
        // by a look at each. What it says holds while nothing changes.
        let resident = |p: &Process| if p.leaving { 0 } else { p.private };
        let known = self.processes.values().map(resident).sum::<usize>()
            + most_shared.max(self.written.0 + self.touched_only());
        if !whole && rests && known + (1 << 20) < most {
            let now = (self.processes.len(), most);
            match &self.looked {
                Some((last, all, shared))
                    if last.0 == now.0 && last.1.abs_diff(now.1) < 1 << 20 =>
                {
                    return Some((all.clone(), *shared));
                }
                _ => whole = Instant::now() >= self.peak_after,
            }
        }
        if !whole && rests {
            let resident = |(&pid, p): (&u32, &Process)| match p.leaving {
                true => (pid, 0, 0),
                false => (pid, p.private, p.shared),
            };
            // What was written to files in memory is also in the shared pages of who has them
            // mapped, and here nothing tells those pages from the others.
            let files = self.written.0 + self.touched_only();
            let all = self.processes.iter().map(resident).collect();
            return Some((all, most_shared.max(files)));
        }
        if Instant::now() < self.scan_after {
            self.whole = whole;
            return None;
        }
        let start = Instant::now();
        for p in self.processes.values_mut().filter(|p| !p.leaving) {
            let (process, account) = (p.handle, p.account);
            // No fault since the last look: nothing new was touched.
            let there = |(&file, known): (&u64, &Known)| {
                known_file(process, file)
                    .is_some_and(|k| (k.ino, k.cuts) == (known.ino, known.cuts))
            };
            let before = p.scanned.as_ref().map(|s| s.0);
            if before == Some(p.faults) && p.files.iter().all(there) {
                continue;
            }
            let mut now = BTreeMap::new();
            for [at, len, file, ..] in views(process, account) {
                if file == 0 || now.contains_key(&file) && p.files.get(&file) == now.get(&file) {
                    continue;
                }
                let Some(known) = known_file(process, file) else {
                    continue;
                };
                now.insert(file, known);
                // It lost bytes: which ones, only a new look tells.
                let cut = |k: &Known| (k.ino, k.cuts) != (known.ino, known.cuts);
                if p.files.get(&file).is_some_and(cut) {
                    mark(&mut p.seen, at, len, false);
                }
            }
            p.files = now;
            let known = p.known_pages();
            let mut new = touched(process, &mut p.seen, || views(process, account));
            // Each page took a fault. If there were more, Windows may have taken some out of the
            // working set before this look.
            let faults = p.faults.wrapping_sub(before.unwrap_or(0)) as usize;
            if p.trimmed && p.known_pages().saturating_sub(known) < faults {
                for v in views(process, account) {
                    read_unseen(process, &v, &mut new, &mut p.seen);
                }
            }
            p.scanned = Some((p.faults, new));
        }
        let mut common = Pages::new();
        let mut all = Vec::new();
        for (&pid, p) in &self.processes {
            let Some((_, t)) = p.scanned.as_ref().filter(|_| !p.leaving) else {
                all.push((pid, 0, 0));
                continue;
            };
            add_pages(&mut common, &t.common);
            for (file, pages) in &t.files {
                let Some(known) = p.files.get(file) else {
                    continue;
                };
                let (last, there, _) = self.files.entry(*file).or_default();
                if (last.ino, last.cuts) != (known.ino, known.cuts) {
                    there.clear();
                }
                *last = *known;
                add_pages(there, pages);
            }
            // Resident shared pages may be of files, which do not count.
            all.push((pid, t.private.max(p.private), t.shared()));
        }
        // A file is there for as long as it has a name or somebody uses it.
        if let Some(any) = self.processes.values().find(|p| p.account != 0) {
            self.files.retain(|&file, (last, pages, more)| {
                let Some(now) = known_file(any.handle, file) else {
                    return false;
                };
                let same = (now.ino, now.cuts) == (last.ino, last.cuts);
                *last = now;
                *more = only_touched(any.handle, file, &now, pages);
                same
            });
        }
        // A large container is not looked at more than half of the time.
        let took = start.elapsed();
        self.scan_after = Instant::now() + took;
        self.peak_after = Instant::now() + 9 * took;
        let shared = bytes_of(&common) + self.written.0 + self.touched_only();
        self.looked = Some(((self.processes.len(), most), all.clone(), shared));
        Some((all, shared))
    }

    /// Bytes of the files in memory that were touched where they are mapped, and that no system
    /// call wrote.
    fn touched_only(&self) -> usize {
        self.files.values().map(|f| f.2).sum()
    }

    fn adj_of(&self, pid: u32) -> i64 {
        self.folder
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f.join(format!("elfo-adj-{pid}"))).ok())
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(self.group.oom_score_adj)
    }

    /// The OOM killer: over the bound, the process of highest badness is killed (or suspended).
    fn check(&mut self, killed: &mut impl FnMut()) {
        if self.group.memory == 0 {
            self.resume();
            return;
        }
        let bound = self.group.total.unwrap_or(usize::MAX);
        // Not a time to look. What is resident says nothing of the sum, since the limit bounds it:
        // taken for the sum, it would let those that wait go on.
        let Some((all, shared)) = self.charged(bound) else {
            return;
        };
        let private: usize = all.iter().map(|p| p.1).sum();
        let there = private + shared;
        // What those that wait are about to write.
        let asks = |p: &Process| read_u64(p.handle, p.account + offset_of!(Account, asks));
        let asked = self.processes.values().filter(|p| p.account != 0);
        let used = there + asked.filter_map(asks).sum::<u64>() as usize;
        self.room = bound.saturating_sub(used) / self.processes.len().max(1);
        let swap = there.saturating_sub(self.group.memory).min(bound);
        self.now.reclaims += u64::from(swap > self.now.swap);
        self.now.swap = swap;
        let resident = self.processes.values().map(|p| p.private).sum::<usize>();
        let current = there.min(self.group.memory);
        self.now.hidden = there.saturating_sub(resident + self.written.0);
        self.now.peak = self.now.peak.max(current);
        self.now.swap_peak = self.now.swap_peak.max(swap);
        if used <= bound {
            self.held = 0;
            self.resume();
            return;
        }
        if used <= self.held || self.reaping() {
            return;
        }
        let Some((pid, v)) = self.victim(&all, bound) else {
            return;
        };
        self.now.ooms += 1;
        if self.group.no_kill {
            let p = self.processes.get_mut(&pid).expect("listed");
            // SAFETY: a handle with the right to suspend.
            p.suspended = unsafe { NtSuspendProcess(p.handle) } >= 0;
            return;
        }
        // Files in memory outlive who wrote them. On Linux the container is at its bound then, and
        // has what the victim leaves to grow in before the next kill. It passed the bound a little
        // here: without those files it has that room above what it has now.
        self.held = match used - self.written.0.min(used) <= bound {
            true => used,
            false => used - v.min(used),
        };
        self.kill(pid, killed);
    }

    /// Whether the last process killed still has memory to give back: nobody else is killed
    /// meanwhile, as on Linux. What it had mapped to share stays charged until its parent, or who
    /// watches in its place, notes its end.
    fn reaping(&mut self) -> bool {
        let Some((pid, files, at)) = &self.reaped else {
            return false;
        };
        let any = self.processes.values().find(|p| p.account != 0);
        let there = at.elapsed() < REAP
            && any.is_some_and(|p| {
                let has = |&file: &u64| {
                    crate::ram::keeps(file, *pid, |from, to, n| read_into(p.handle, from, to, n))
                };
                files.iter().any(has)
            });
        if !there {
            // What was counted before this may still have it: the next look decides.
            self.reaped = None;
            self.looked = None;
            self.whole = true;
        }
        true
    }

    /// Whom Linux would kill (`oom_badness`), and the bytes it has: the most of its memory, resident or
    /// swapped, with its page tables and its adjustment in thousandths of the bound. -1000 is
    /// never killed.
    fn victim(&self, all: &[Charge], bound: usize) -> Option<(u32, usize)> {
        all.iter()
            .filter(|p| !self.processes[&p.0].suspended && !self.processes[&p.0].leaving)
            .filter_map(|&(pid, private, shared)| {
                let adj = self.adj_of(pid);
                (adj > -1000).then(|| {
                    let has = private + shared;
                    let badness = (has + self.processes[&pid].page_tables()) as i128
                        + i128::from(adj) * bound as i128 / 1000;
                    (badness, pid, has)
                })
            })
            .max()
            .map(|(_, pid, has)| (pid, has))
    }

    /// SIGKILL to one process.
    fn kill(&mut self, pid: u32, killed: &mut impl FnMut()) {
        for (at, p) in self.processes.iter().filter(|_| crate::trace::enabled()) {
            crate::trace!(
                "oom kills {pid}: process {at} may have {} KiB resident and has {} private and {} \
                 shared, committed {} and {}; looked at {}: {:?}; its record {:#x} names {} files",
                p.cap >> 10,
                p.private >> 10,
                p.shared >> 10,
                p.commit >> 10,
                p.shared_commit >> 10,
                p.trimmed,
                p.scanned.as_ref().map(|s| (s.1.private, s.1.shared())),
                p.account,
                views(p.handle, p.account).len()
            );
        }
        let Some(p) = self.processes.remove(&pid) else {
            return;
        };
        let mut files: Vec<u64> = views(p.handle, p.account).iter().map(|v| v[2]).collect();
        files.retain(|&file| file != 0);
        // SAFETY: a handle with the right to terminate, and to wait for the end.
        unsafe {
            let code = crate::process::killed_code(crate::signals::SIGKILL);
            crate::files::socket::closing::close_of(p.handle);
            if TerminateProcess(p.handle, code) == 0 {
                return;
            }
            // Gone before the next look, or it would be counted again.
            WaitForSingleObject(p.handle, 1000);
        }
        self.reaped = Some((pid, files, Instant::now()));
        self.now.kills += 1;
        self.rebalance = true;
        killed();
    }

    /// Windows refused memory to a process (`charge::starved`). One that reached what a single
    /// process may commit is the one to end, since no other can give it room. Otherwise the machine
    /// is out of memory, and as when Linux is, the process of highest badness goes.
    fn rescue(&mut self, killed: &mut impl FnMut()) {
        let mut asking = Vec::new();
        for (&pid, p) in self.processes.iter_mut().filter(|p| p.1.account != 0) {
            let at = p.account + offset_of!(Account, refused);
            if let Some(n) = read_u64(p.handle, at).filter(|&n| n != p.refused) {
                p.refused = n;
                asking.push(pid);
            }
        }
        // Who asked before the last kill was over asks again if that did not make room for it.
        let just = self.rescued.is_some_and(|t| t.elapsed() < AFTER_A_KILL);
        if asking.is_empty() || just {
            return;
        }
        let most = most_of_one(self.job).saturating_sub(64 << 20);
        let full = asking.iter().find(|p| self.processes[p].commit >= most);
        // Nobody but the asker can make room: with the OOM killer disabled it waits for that.
        if full.is_some() && self.group.no_kill {
            return;
        }
        let victim = full.copied().or_else(|| {
            let machine = i128::from(machine_memory());
            self.processes
                .iter()
                .filter_map(|(&pid, p)| {
                    let adj = self.adj_of(pid);
                    let badness = p.commit as i128 + i128::from(adj) * machine / 1000;
                    (adj > -1000).then_some((badness, pid))
                })
                .max()
                .map(|v| v.1)
        });
        self.now.ooms += 1;
        if let Some(pid) = victim {
            self.kill(pid, killed);
            self.rescued = Some(Instant::now());
        }
        for p in asking.iter().filter_map(|p| self.processes.get(p)) {
            if !p.ack.is_null() {
                // SAFETY: our copy of its event.
                unsafe { SetEvent(p.ack) };
            }
        }
    }

    fn resume(&mut self) {
        for p in self.processes.values_mut().filter(|p| p.suspended) {
            // SAFETY: suspended by `check` through this handle.
            unsafe { NtResumeProcess(p.handle) };
            p.suspended = false;
        }
    }

    /// `memory.events`, `memory.peak` and the swap, for the guest.
    fn report(&mut self) {
        // The small changes are told once memory rests.
        let due = self.now.far_from(&self.reported) || self.calm > 0 && self.now != self.reported;
        if due && let Some(f) = &self.folder {
            let file = f.join(format!("elfo-oom-{}", self.id));
            if rewrite(&file, &self.now.text()).is_ok() {
                self.reported = self.now;
            }
        }
    }

    /// What `update` wrote.
    fn reload(&mut self) {
        let Some(f) = &self.folder else { return };
        let path = f.join(format!("elfo-limits-{}", self.id));
        let Ok(changed) = std::fs::metadata(&path).and_then(|m| m.modified()) else {
            return;
        };
        if self.stamp == Some(changed) {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        self.stamp = Some(changed);
        let group = Cgroup::parse(&crate::limits::decode(&text));
        if group != self.group {
            self.group = group;
            self.rebalance = true;
            self.release();
            self.resume();
            for p in self.processes.values_mut() {
                p.scanned = None;
                // Read its record again, to tell it whether the bound still holds.
                p.account = 0;
            }
            let handles: Vec<HANDLE> = self.processes.values().map(|p| p.handle).collect();
            handles.into_iter().for_each(|h| self.priorities(h));
            // The loop does not look at an idle container, and the processes would go on
            // waiting for an answer at every exit: turn their accounting off now.
            if self.group.idle() {
                self.hear();
                self.answer();
            }
        }
    }

    /// Milliseconds until the next look: sooner the closer the container is to its limit.
    fn pause(&mut self) -> u32 {
        if self.group.idle() {
            self.calm = 1;
            return 250;
        }
        let resident: usize = self.processes.values().map(Process::resident).sum();
        let base = match self.group.memory {
            0 => {
                self.calm = 1;
                return 250;
            }
            m if resident > m / 4 || self.processes.len() > 1 => 1,
            _ => 4,
        };
        // A container whose processes hold the same memory, record nothing and come and go
        // never is not looked at a thousand times a second: any change brings the short pause
        // back. What a process records waits at most this long, once.
        let read: u64 = self.processes.values().map(|p| p.read).sum();
        let now = (resident, read, self.processes.len());
        let moved =
            now.1 != self.last.1 || now.2 != self.last.2 || now.0.abs_diff(self.last.0) > 256 << 10;
        self.last = now;
        self.calm = if moved {
            0
        } else {
            self.calm.saturating_add(1)
        };
        match self.calm {
            0..=200 => base,
            201..=1000 => base.max(10),
            _ => base.max(40),
        }
    }
}

/// Waits for the container's first process (`first` is its pid), running its cgroup: `group` is
/// what it starts with and `update` rewrites the file in `folder`. `killed` runs on each kill.
pub fn wait(
    job: HANDLE,
    process: HANDLE,
    first: u32,
    group: Cgroup,
    id: u32,
    folder: Option<PathBuf>,
    mut killed: impl FnMut(),
) {
    // It looks at the processes of its container, also at one not yet held by its creator.
    if crate::section::only_what_is_ours() {
        crate::trace!("gave up the privilege to open any process");
    }
    // SAFETY: a new port, closed below.
    let port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1) };
    let link = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
        CompletionKey: job,
        CompletionPort: port,
    };
    // SAFETY: the struct of the size passed; the port tells of processes starting and ending.
    unsafe {
        SetInformationJobObject(
            job,
            JobObjectAssociateCompletionPortInformation,
            (&raw const link).cast(),
            size_of_val(&link) as u32,
        )
    };
    let mut m = Monitor::new(job, port, group, id, folder);
    // Linux charges memory as it is touched. This looks from outside, woken by a timer, and would
    // wait for the turns of the programs it looks after.
    // SAFETY: pseudo-handle of the current thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    // SAFETY: an unnamed timer, closed below.
    let timer = unsafe {
        CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    };
    let mut reloaded = Instant::now();
    let mut woken = false;
    let mut thaw_after = Instant::now();
    loop {
        if Instant::now() >= thaw_after
            && let Some(dir) = &m.folder
        {
            crate::status::drop_forgotten_freeze(dir, id);
            thaw_after = Instant::now() + Duration::from_millis(100);
        }
        if !m.group.idle() {
            m.look();
            m.share();
            m.hear();
            m.check(&mut killed);
            // Before a process goes on: whoever waits for its end reads it.
            m.report();
            m.answer();
        } else {
            // `memory.peak` is there without a limit too.
            m.look();
            if woken {
                m.hear();
                m.answer();
            }
        }
        if woken {
            m.rescue(&mut killed);
        }
        m.report();
        // A wait of a few milliseconds is only that short on a high resolution timer.
        let wait = m.pause();
        let pause = -i64::from(wait) * 10_000;
        // SAFETY: the caller's process handle and the timer made above.
        unsafe {
            if !timer.is_null()
                && SetWaitableTimer(timer, &pause, 0, None, std::ptr::null(), 0) != 0
            {
                // A process that waits to be heard does not wait out the pause.
                let all = [process, timer, wake_event()];
                let count = if all[2].is_null() { 2 } else { 3 };
                woken = WaitForMultipleObjects(count, all.as_ptr(), 0, INFINITE) == 2;
            } else {
                WaitForSingleObject(process, wait);
            }
        }
        let mut first_gone = false;
        loop {
            let (mut message, mut key, mut data) =
                (0u32, 0usize, std::ptr::null_mut::<OVERLAPPED>());
            // SAFETY: valid outputs; without a message nothing is written.
            if unsafe { GetQueuedCompletionStatus(m.port, &mut message, &mut key, &mut data, 0) }
                == 0
            {
                break;
            }
            if matches!(message, MSG_EXIT_PROCESS | MSG_ABNORMAL_EXIT_PROCESS) {
                let pid = data as usize as u32;
                if let Some(f) = &m.folder {
                    let _ = std::fs::remove_file(f.join(format!("elfo-adj-{pid}")));
                    let _ = std::fs::remove_file(f.join(format!("elfo-account-{pid}")));
                }
                first_gone |= pid == first;
            }
            m.rebalance = true;
        }
        // SAFETY: the caller's process handle.
        let waited = unsafe { WaitForSingleObject(process, if first_gone { 1000 } else { 0 }) };
        if waited != WAIT_TIMEOUT {
            break;
        }
        if reloaded.elapsed() >= Duration::from_millis(100) {
            reloaded = Instant::now();
            m.reload();
        }
    }
    // SAFETY: made above (closing null is harmless).
    unsafe {
        CloseHandle(timer);
        CloseHandle(m.port);
    }
}

/// The most one process of the Job may commit.
fn most_of_one(job: HANDLE) -> usize {
    // SAFETY: plain data of the size passed, filled in by the call.
    unsafe {
        let mut l: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        let ok = QueryInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw mut l).cast(),
            size_of_val(&l) as u32,
            std::ptr::null_mut(),
        );
        let bound = l.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_PROCESS_MEMORY != 0;
        if ok != 0 && bound {
            l.ProcessMemoryLimit
        } else {
            usize::MAX
        }
    }
}

fn machine_memory() -> u64 {
    // SAFETY: the struct carries its size.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = size_of_val(&m) as u32;
        GlobalMemoryStatusEx(&mut m);
        m.ullTotalPhys
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Between two looks at what is swapped out, the resident memory alone is always under the
    /// limit: that must not let go on who waits at it.
    #[test]
    fn who_waits_at_the_limit_goes_on_only_with_room() {
        use std::os::windows::{io::IntoRawHandle, process::CommandExt};
        const NO_WINDOW: u32 = 0x0800_0000;
        let child = std::process::Command::new("cmd")
            .args(["/c", "set /p x="])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .creation_flags(NO_WINDOW)
            .spawn();
        let mut child = child.expect("start a process");
        let handle = std::os::windows::io::AsHandle::as_handle(&child)
            .try_clone_to_owned()
            .expect("copy the handle");
        let pid = child.id();
        let own = |bytes: usize| Touched {
            private: bytes,
            ..Touched::default()
        };
        let mut process = Process::new(handle.into_raw_handle());
        process.private = 40 << 20;
        process.commit = 120 << 20;
        process.cap = 50 << 20;
        process.trimmed = true;
        process.scanned = Some((0, own(60 << 20)));
        let limits = ["memory", "memswap"].map(|k| (k.to_string(), (50 << 20).to_string()));
        let mut kv: BTreeMap<String, String> = limits.into();
        kv.insert("oom_kill_disable".to_string(), "true".to_string());
        let none = std::ptr::null_mut();
        let mut m = Monitor::new(none, none, Cgroup::parse(&kv), 0, None);
        m.processes.insert(pid, process);
        let mut killed = || panic!("the OOM killer is disabled");
        m.check(&mut killed);
        assert!(m.processes[&pid].suspended, "over the limit it waits");
        m.scan_after = Instant::now() + Duration::from_secs(3600);
        m.check(&mut killed);
        assert!(m.processes[&pid].suspended, "it was not looked at again");
        m.scan_after = Instant::now();
        m.processes.get_mut(&pid).expect("listed").scanned = Some((0, own(30 << 20)));
        m.check(&mut killed);
        // The resident memory is what counts then: 40 MB.
        assert!(!m.processes[&pid].suspended, "there is room again");
        child.kill().expect("end the process");
        child.wait().expect("wait for its end");
    }

    /// Pages seen in shared memory are still charged once trimmed. Of those that were not seen
    /// before, Windows may say nothing: how many it tells of is printed, for each version.
    #[test]
    fn trimmed_shared_memory_is_still_charged() {
        const SIZE: usize = 8 << 20;
        let s = crate::section::create_anon(SIZE as u64).expect("section");
        let view = crate::section::map(
            &s,
            0,
            SIZE as u64,
            windows_sys::Win32::System::Memory::PAGE_READWRITE,
            None,
        )
        .expect("view")
        .base;
        // SAFETY: the view just made.
        unsafe { std::ptr::write_bytes(view as *mut u8, 1, SIZE) };
        // SAFETY: the pseudo-handle of this process.
        let me = unsafe { GetCurrentProcess() };
        let there = |seen: &BTreeMap<usize, u64>| -> u32 {
            (view as usize / PAGE..(view as usize + SIZE) / PAGE)
                .map(|p| (seen.get(&(p / 64)).copied().unwrap_or(0) >> (p % 64)) as u32 & 1)
                .sum()
        };
        let mut seen = BTreeMap::new();
        touched(me, &mut seen, Vec::new);
        assert_eq!(there(&seen), (SIZE / PAGE) as u32);
        // Twice, as the first may only unlock.
        crate::section::trim(view, SIZE as u64);
        crate::section::trim(view, SIZE as u64);
        let mut anew = BTreeMap::new();
        touched(me, &mut anew, Vec::new);
        crate::trace::print(&format!(
            "of {} trimmed shared pages Windows tells of {}\n",
            SIZE / PAGE,
            there(&anew)
        ));
        touched(me, &mut seen, Vec::new);
        assert_eq!(there(&seen), (SIZE / PAGE) as u32);
        // A file of the root, mapped after the look began.
        let looked = std::cell::Cell::new(false);
        touched(me, &mut seen, || match looked.replace(true) {
            false => Vec::new(),
            true => vec![[view, SIZE as u64, 0, 0, 0, 0]],
        });
        assert_eq!(there(&seen), 0);
        crate::section::unmap(view);
    }

    /// As Linux counts them: a last level table for each 2 MiB touched, and what leads to it.
    #[test]
    fn page_tables_follow_what_is_touched() {
        let mut p = Process::new(std::ptr::null_mut());
        assert_eq!(p.page_tables(), PAGE);
        mark(&mut p.seen, 0x7000_0000_0000, 4 << 20, true);
        assert_eq!(p.page_tables(), (1 + 2 + 1 + 1) * PAGE);
        mark(&mut p.seen, 0x10_0000, 1, true);
        assert_eq!(p.page_tables(), (1 + 3 + 2 + 2) * PAGE);
    }

    #[test]
    fn the_victim_is_the_one_of_linux() {
        const M: usize = 1 << 20;
        let folder = std::env::temp_dir().join(format!("elfo-victim-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let none = std::ptr::null_mut();
        let mut m = Monitor::new(none, none, group(&[]), 0, Some(folder.clone()));
        let all = [(1, 10 * M, M), (2, 60 * M, M), (3, 5 * M, 40 * M)];
        for (pid, ..) in all {
            m.processes.insert(pid, Process::new(none));
        }
        let adj = |pid: u32, v: i64| {
            std::fs::write(folder.join(format!("elfo-adj-{pid}")), v.to_string()).expect("write");
        };
        let chosen = || m.victim(&all, 100 * M).map(|v| v.0);
        // The one of most memory, whoever made it grow last.
        assert_eq!(chosen(), Some(2));
        // Thousandths of the bound: 61 - 20 is less than 45.
        adj(2, -200);
        assert_eq!(chosen(), Some(3));
        adj(1, 400);
        assert_eq!(chosen(), Some(1));
        adj(1, -1000);
        adj(3, -1000);
        assert_eq!(chosen(), Some(2));
        adj(2, -1000);
        assert_eq!(chosen(), None);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn room_comes_from_who_rests() {
        const M: usize = 1 << 20;
        // Below the limit each one can grow.
        assert_eq!(
            shares(160 * M, &[(60 * M, true), (20 * M, false)]),
            [100 * M, 60 * M]
        );
        // At the limit a new process grows, from the first look on, at the cost of the one at rest.
        let mut all = [(159 * M, false), (M, true)];
        for _ in 0..8 {
            let caps = shares(160 * M, &all);
            assert!(caps.iter().sum::<usize>() <= 160 * M);
            assert!(caps[1] >= all[1].0 + 9 * M, "{caps:?}");
            all = [(caps[0], false), (caps[1], true)];
        }
        // All of them hungry: towards equal parts, and no further.
        let mut all = [(150 * M, true), (10 * M, true)];
        for _ in 0..40 {
            let caps = shares(160 * M, &all);
            assert!(caps.iter().sum::<usize>() <= 160 * M);
            all = [(caps[0], true), (caps[1], true)];
        }
        assert!(all[0].0.abs_diff(all[1].0) <= 20 * M, "{all:?}");
        // More than the limit, as when it is lowered.
        let caps = shares(100 * M, &[(300 * M, false), (100 * M, false)]);
        assert_eq!(caps, [75 * M, 25 * M]);
    }

    fn group(items: &[(&str, &str)]) -> Cgroup {
        Cgroup::parse(
            &items
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        )
    }

    #[test]
    fn swap_follows_docker() {
        assert_eq!(group(&[("memory", "100")]).total, Some(200));
        assert_eq!(
            group(&[("memory", "100"), ("memswap", "150")]).total,
            Some(150)
        );
        assert_eq!(group(&[("memory", "100"), ("memswap", "-1")]).total, None);
        assert_eq!(group(&[]).total, None);
    }

    #[test]
    fn reports_read_back() {
        let r = Report {
            kills: 1,
            swap: 2,
            swap_peak: 3,
            peak: 4,
            ooms: 5,
            reclaims: 6,
            hidden: 7,
        };
        assert_eq!(Report::parse(&r.text()), r);
        assert_eq!(Report::parse(""), Report::default());
    }

    #[test]
    fn hints_of_swappiness() {
        let g = group(&[("swappiness", "0")]);
        assert_eq!(g.memory_priority(), Some(5));
        let g = group(&[("swappiness", "100")]);
        assert_eq!(g.memory_priority(), Some(1));
        assert!(group(&[]).idle());
    }
}
