//! Vectored Exception Handler: catches the int3s planted by `rewrite` and
//! runs the matching syscall or fs: access, then resumes execution.
//! On x64 Windows reports `Rip` pointing at the int3 itself.

use crate::mm::Fault;
use crate::ptrace::{tracee, watch};
use crate::rewrite::{arrive, plain};
use crate::signals::delivery::{self, SYS_RT_SIGRETURN, SYS_SIGALTSTACK};
use crate::signals::{self, Info};
use crate::sites::Sites;
use crate::{breakpoints, fsemu, process, sys, threads, trace};
use iced_x86::{Code, Instruction};
use std::arch::asm;
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Once, RwLock};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};

const EXCEPTION_GUARD_PAGE: u32 = 0x8000_0001;
const EXCEPTION_BREAKPOINT: u32 = 0x8000_0003;
const EXCEPTION_ACCESS_VIOLATION: u32 = 0xC000_0005;
const EXCEPTION_SINGLE_STEP: u32 = 0x8000_0004;
const EXCEPTION_DATATYPE_MISALIGNMENT: u32 = 0x8000_0002;
const EXCEPTION_IN_PAGE_ERROR: u32 = 0xC000_0006;
const EXCEPTION_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;
const EXCEPTION_FLT_FIRST: u32 = 0xC000_008D;
const EXCEPTION_FLT_LAST: u32 = 0xC000_0093;
const EXCEPTION_INT_DIVIDE_BY_ZERO: u32 = 0xC000_0094;
const EXCEPTION_INT_OVERFLOW: u32 = 0xC000_0095;
const EXCEPTION_PRIV_INSTRUCTION: u32 = 0xC000_0096;
const SSE_MULTIPLE: u32 = 0xC000_02B5;
const SSE_MULTIPLE_2: u32 = 0xC000_02B4;
const SI_KERNEL: i32 = 128;
const CONTINUE_SEARCH: i32 = 0;
const CONTINUE_EXECUTION: i32 = -1;

static SITES: RwLock<Sites> = RwLock::new(Sites::new());
static INSTALL: Once = Once::new();

/// Adds rewritten sites (image or executable region mapped later).
pub fn add_sites(list: Vec<Instruction>) {
    trace!("{} rewritten sites", list.len());
    SITES.write().expect("sites table poisoned").extend(list);
}

/// The original bytes are back: the site ceases to exist.
pub fn remove_site(ip: u64) {
    SITES.write().expect("sites table poisoned").remove(ip);
}

/// The original instruction of the site at `ip`.
pub fn site(ip: u64) -> Option<Instruction> {
    SITES.read().ok().and_then(|s| s.get(ip).copied())
}

/// execve: the old program's sites cease to exist, except those of the images that stay.
pub fn keep_sites(ranges: &[(u64, u64)]) {
    SITES.write().expect("sites table poisoned").keep(ranges);
    crate::rewrite::plain::keep(ranges);
    crate::rewrite::keep_blocks(ranges);
}

/// Installs the handler (once, before jumping into the guest).
pub fn install() {
    INSTALL.call_once(|| {
        let name: Vec<u16> = "vcruntime140.dll\0".encode_utf16().collect();
        // SAFETY: a name that ends in zero.
        COPIES.store(
            unsafe { GetModuleHandleW(name.as_ptr()) } as u64,
            Ordering::Relaxed,
        );
        // SAFETY: the handler has the required signature and lives for the whole process.
        unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
    });
}

/// Does this process run a program?
pub fn installed() -> bool {
    INSTALL.is_completed()
}

thread_local! {
    static TOLERATE_INVALID_HANDLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The process is ending: its handles are closed while other threads may still be waiting on them.
static ENDING: AtomicBool = AtomicBool::new(false);

/// From here on the exception is ignored in every thread, which would otherwise end the process
/// with it, and the parent would see it killed.
pub fn tolerate_invalid_handle_from_now_on() {
    ENDING.store(true, Ordering::Relaxed);
}

/// Runs `f` with the "invalid handle" exception (raised after a syscall on a handle another thread
/// has just closed) ignored: the call then simply returns its error.
pub fn tolerate_invalid_handle<R>(f: impl FnOnce() -> R) -> R {
    let before = TOLERATE_INVALID_HANDLE.with(|t| t.replace(true));
    let r = f();
    TOLERATE_INVALID_HANDLE.with(|t| t.set(before));
    r
}

/// The kernel writes the exception record on the stack in use, but the handler does not have
/// to stay there: a guest stack can be a few KB (Go), and what is below it is guest memory.
unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: Windows passes valid pointers for the duration of the handler call.
    let ctx = unsafe { &mut *(*info).ContextRecord };
    breakpoints::leave_alone(ctx);
    crate::mm::pause_step();
    // SAFETY: the same pointers Windows passed.
    let result = unsafe { on_host_stack(info) };
    // Changed by the handler through `info`.
    // SAFETY: as above.
    breakpoints::heed(unsafe { &mut *(*info).ContextRecord });
    result
}

/// Runs [`handle`] off the guest's stack.
unsafe fn on_host_stack(info: *mut EXCEPTION_POINTERS) -> i32 {
    // An `fs:` access right after a thread switch: Windows zeroed the FS register.
    // SAFETY: Windows passes valid pointers for the duration of the handler call.
    let fault =
        unsafe { (*(*info).ExceptionRecord).ExceptionCode as u32 } == EXCEPTION_ACCESS_VIOLATION;
    if fault && fsemu::restore_base() {
        return CONTINUE_EXECUTION;
    }
    let (rsp, base, limit, host): (u64, u64, u64, u64);
    let slot = u64::from(crate::process::teb_stack_host());
    // SAFETY: reads rsp, the Windows stack bounds of the TEB and the loader's TLS slot.
    unsafe {
        asm!("mov {}, rsp", "mov {}, gs:[0x8]", "mov {}, gs:[0x1478]", "mov {}, gs:[{s}]",
            out(reg) rsp, out(reg) base, out(reg) limit, out(reg) host, s = in(reg) slot,
            options(nostack, readonly, preserves_flags));
    }
    if host == 0 || (limit..base).contains(&rsp) {
        // SAFETY: the same pointer Windows passed.
        return unsafe { handle(info) };
    }
    let result: u64;
    // SAFETY: `host` is an aligned address of this thread's Windows stack with nothing alive
    // below it; r12 keeps the current rsp across the call.
    unsafe {
        asm!("mov r12, rsp", "mov rsp, {h}", "sub rsp, 32", "call {f}", "mov rsp, r12",
            h = in(reg) host, f = in(reg) handle as *const () as u64, in("rcx") info,
            lateout("rax") result, out("r12") _, clobber_abi("system"));
    }
    result as i32
}

unsafe extern "system" fn handle(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: Windows passes valid pointers for the duration of the handler call.
    let (code, ctx) = unsafe {
        (
            (*(*info).ExceptionRecord).ExceptionCode as u32,
            &mut *(*info).ContextRecord,
        )
    };
    if code == 0xC000_0008
        && (TOLERATE_INVALID_HANDLE.with(std::cell::Cell::get) || ENDING.load(Ordering::Relaxed))
    {
        return CONTINUE_EXECUTION;
    }
    if code == EXCEPTION_GUARD_PAGE {
        // SAFETY: the parameters are the same as on access faults.
        let addr = unsafe { (*(*info).ExceptionRecord).ExceptionInformation[1] as u64 };
        let _d = threads::enter();
        crate::mm::stack_grows(addr);
        return CONTINUE_EXECUTION;
    }
    if code == EXCEPTION_ACCESS_VIOLATION || code == EXCEPTION_IN_PAGE_ERROR {
        // SAFETY: on access faults the parameters are the type and the address.
        let (kind, addr) = unsafe {
            let e = &(*(*info).ExceptionRecord).ExceptionInformation;
            (e[0], e[1] as u64)
        };
        {
            let _d = threads::enter();
            if let Some(what) = crate::mm::fault(addr, kind, ctx.Rip, ctx.Rsp) {
                drop(_d);
                return go_on(ctx, what);
            }
            if crate::mm::missing(addr) {
                return CONTINUE_EXECUTION;
            }
            // An `fs:` access that was not rewritten, where the register cannot be loaded.
            if code == EXCEPTION_ACCESS_VIOLATION
                && kind != 8
                && let Some(done) = fsemu::access(ctx, addr)
            {
                return done.map_or_else(
                    |e| {
                        eprintln!("[loader] {e} (at 0x{:x})", ctx.Rip);
                        crate::process::leave(134)
                    },
                    |()| CONTINUE_EXECUTION,
                );
            }
        }
        if let Some(rip) = crate::sys::pointers::recover(ctx.Rip) {
            ctx.Rip = rip;
            return CONTINUE_EXECUTION;
        }
        let beyond = {
            let _d = threads::enter();
            crate::mm::end_beyond(addr)
        };
        let (signal, code) = if code == EXCEPTION_IN_PAGE_ERROR || beyond {
            (signals::SIGBUS, 2)
        } else {
            // 1 = nothing mapped, 2 = no permission.
            (
                signals::SIGSEGV,
                if crate::mm::mapped(addr) { 2 } else { 1 },
            )
        };
        return fail(ctx, signal, code, addr);
    }
    if breakpoints::differ(ctx) {
        let _d = threads::enter();
        crate::mm::doubt_stops();
    }
    if code == EXCEPTION_SINGLE_STEP {
        if crate::mm::step_rwx() {
            ctx.EFlags &= !delivery::TF;
            return if BOTH_STEP.take() {
                stepped(ctx)
            } else {
                CONTINUE_EXECUTION
            };
        }
        let hits = if tracee::active() {
            watch::hit(ctx.Dr6)
        } else {
            0
        };
        if hits != 0 {
            // The loader does in the program's memory what the kernel would.
            if threads::in_module(ctx.Rip) {
                return CONTINUE_EXECUTION;
            }
            if !breakpoints::after_a_step(ctx) {
                watch::status(hits);
                if watch::before(hits) {
                    delivery::passes();
                }
                let rip = ctx.Rip;
                return fail(ctx, signals::SIGTRAP, 4, rip);
            }
        }
        let _d = threads::enter();
        // A step to where the processor stops: first the step, and the stop when it goes on.
        let new = breakpoints::after_a_step(ctx)
            && (!breakpoints::stopped(ctx) || LAST_STEP.get()[0] != ctx.Rip);
        if !new && let Some(what) = crate::mm::came(ctx.Rip, ctx.Rsp, breakpoints::stopped(ctx)) {
            drop(_d);
            // Windows clears the flag at this exception too, and nothing ran since the step here.
            if LAST_STEP.get()[0] == ctx.Rip {
                ctx.EFlags |= delivery::TF;
            }
            return go_on(ctx, what);
        }
    }
    // A thread that `poke` moved off its guest code to receive a signal.
    if code == EXCEPTION_BREAKPOINT
        && ctx.Rip == threads::hijack_address()
        && let Some((rip, rsp)) = threads::take_hijack()
    {
        (ctx.Rip, ctx.Rsp) = arrive::original(rip, rsp).unwrap_or((rip, rsp));
        let _d = threads::enter();
        delivery::divert(ctx, None);
        return CONTINUE_EXECUTION;
    }
    let rip = ctx.Rip;
    match code {
        EXCEPTION_BREAKPOINT => {}
        EXCEPTION_SINGLE_STEP => return stepped(ctx),
        EXCEPTION_ILLEGAL_INSTRUCTION => return fail(ctx, signals::SIGILL, 2, rip),
        EXCEPTION_INT_DIVIDE_BY_ZERO | EXCEPTION_INT_OVERFLOW => {
            return fail(ctx, signals::SIGFPE, 1, rip);
        }
        EXCEPTION_FLT_FIRST..=EXCEPTION_FLT_LAST | SSE_MULTIPLE | SSE_MULTIPLE_2 => {
            return fail(ctx, signals::SIGFPE, 3, rip);
        }
        EXCEPTION_PRIV_INSTRUCTION => return fail(ctx, signals::SIGSEGV, SI_KERNEL, 0),
        EXCEPTION_DATATYPE_MISALIGNMENT => return fail(ctx, signals::SIGBUS, 1, 0),
        _ => {
            crate::trace!("exception 0x{code:x} at 0x{rip:x}");
            return CONTINUE_SEARCH;
        }
    }
    let found = {
        let _d = threads::enter();
        self::site(ctx.Rip)
    };
    if found.is_none() {
        // Another thread may have undone or redone the site between the int3 and the lookup.
        let _d = threads::enter();
        let has = || SITES.read().is_ok_and(|s| s.get(rip).is_some());
        if crate::mm::point_changed(rip, has) {
            return CONTINUE_EXECUTION;
        }
    }
    let Some(site) = found else {
        // The program's own int3: Linux reports the rip after it.
        if threads::in_module(rip) {
            return CONTINUE_SEARCH;
        }
        settle(ctx);
        ctx.Rip += 1;
        return fail(ctx, signals::SIGTRAP, SI_KERNEL, 0);
    };
    run_site(ctx, site)
}

thread_local! {
    /// The one instruction the loader steps over is one the program steps over too.
    static BOTH_STEP: Cell<bool> = const { Cell::new(false) };
    /// The last place the program stepped to: where it runs, where that is in its code, and its stack
    /// pointer there. Zeros once it steps no more.
    static LAST_STEP: Cell<[u64; 3]> = const { Cell::new([0; 3]) };
}

/// The program runs one instruction at a time. It sees its own, wherever they run, and nothing of
/// what the loader put in their way.
fn stepped(ctx: &mut CONTEXT) -> i32 {
    let rip = ctx.Rip;
    if threads::in_module(rip) {
        delivery::steps_in(ctx);
        return CONTINUE_EXECUTION;
    }
    ctx.EFlags |= delivery::TF;
    if crate::rewrite::em_stub(rip) {
        return CONTINUE_EXECUTION;
    }
    let of = arrive::original(rip, ctx.Rsp).map_or(rip, |o| o.0);
    let [before, before_of, before_rsp] = LAST_STEP.replace([rip, of, ctx.Rsp]);
    // One instruction may be several in a copy, or a jump to where it is.
    if of == before_of && rip != before {
        return CONTINUE_EXECUTION;
    }
    // Windows clears the flag before anybody can see if the instruction did.
    if let Some(flags) = loaded_flags(before, before_rsp, rip, ctx.Rsp) {
        let own = flags & u64::from(delivery::TF) != 0;
        delivery::steps_itself(own);
        if !own {
            ctx.EFlags &= !delivery::TF;
            LAST_STEP.set([0; 3]);
        }
    }
    watch::status(watch::STEPPED | watch::hit(ctx.Dr6));
    fail(ctx, signals::SIGTRAP, 2, of)
}

/// The tracer of this thread has it do the one instruction at `rip`, in the program's code.
pub fn steps_from(rip: u64, rsp: u64) {
    LAST_STEP.set([rip, rip, rsp]);
}

/// The flags that the instruction just done, which left `rip` and `rsp`, took from the stack. It was
/// at `before`, with `before_rsp`; zero if that is not known.
fn loaded_flags(before: u64, before_rsp: u64, rip: u64, rsp: u64) -> Option<u64> {
    const POPF: u8 = 0x9D;
    const IRET: u8 = 0xCF;
    // SAFETY: code that just ran, and what it took from the stack, not written since: Windows puts
    // the exception further below.
    let byte = |at: u64| unsafe { crate::mem::slice(at, 1) }[0];
    let at = match before {
        // What is before the page may not be there.
        0 if rip.is_multiple_of(crate::mm::PAGE) => return None,
        0 => rip - 1,
        _ => before,
    };
    let from = match byte(at) {
        POPF if rip == at + 1 => rsp - 8,
        0x48 if before != 0 && byte(at + 1) == IRET => before_rsp + 16,
        _ => return None,
    };
    // SAFETY: as above.
    Some(unsafe { crate::mem::read(from, 8) })
}

/// Runs what `site`, where `ctx` is, stands for.
fn run_site(ctx: &mut CONTEXT, mut site: Instruction) -> i32 {
    {
        let _d = threads::enter();
        crate::trace!(
            "veh trap 0x{:x} {}",
            site.ip(),
            match site.code() {
                Code::Syscall => "sys",
                Code::Jmp_rel32_64 => "signal",
                _ => "fs",
            }
        );
    }
    if site.code() != Code::Jmp_rel32_64
        && let Some((of, _)) = arrive::original(site.ip(), 0)
    {
        site.set_ip(of);
    }
    if let Err(e) = trap(ctx, &site) {
        eprintln!("[loader] {e} (at 0x{:x})", site.ip());
        crate::process::leave(134);
    }
    if ctx.EFlags & delivery::TF != 0 && !matches!(site.code(), Code::Syscall | Code::Jmp_rel32_64)
    {
        return stepped(ctx);
    }
    CONTINUE_EXECUTION
}

/// What the code at hand needs after a fault in it.
fn go_on(ctx: &mut CONTEXT, what: Fault) -> i32 {
    match what {
        Fault::Retry => {}
        Fault::Go(rip) => ctx.Rip = rip,
        // One instruction with everything unprotected.
        Fault::Step(rip, rsp) => {
            (ctx.Rip, ctx.Rsp) = (rip, rsp);
            BOTH_STEP.set(ctx.EFlags & delivery::TF != 0);
            ctx.EFlags |= delivery::TF;
            let _d = threads::enter();
            if !crate::mm::begin_step() {
                drop(_d);
                return fail(ctx, signals::SIGILL, 2, rip);
            }
        }
        Fault::Site => {
            let found = {
                let _d = threads::enter();
                site(ctx.Rip)
            };
            // Undone meanwhile: the arrival is repeated.
            return found.map_or(CONTINUE_EXECUTION, |site| run_site(ctx, site));
        }
        Fault::Illegal => {
            let rip = ctx.Rip;
            return fail(ctx, signals::SIGILL, 2, rip);
        }
    }
    CONTINUE_EXECUTION
}

/// From a copy of code to the program's own.
fn settle(ctx: &mut CONTEXT) {
    if let Some((rip, rsp)) = arrive::original(ctx.Rip, ctx.Rsp) {
        (ctx.Rip, ctx.Rsp) = (rip, rsp);
    } else if let Some((rip, rsp, saved)) = crate::rewrite::original(ctx.Rip, ctx.Rsp) {
        (ctx.Rip, ctx.Rsp) = (rip, rsp);
        if let Some((r, was)) = saved {
            crate::regs::write(ctx, r, was).expect("a register of the loader's choice");
        }
    }
}

/// Fault in the guest's own code: becomes a signal. A loader or Windows fault goes on.
fn fail(ctx: &mut CONTEXT, signal: u32, code: i32, address: u64) -> i32 {
    if threads::in_module(ctx.Rip) {
        // One in the loader itself, or in what copies memory for it, ends the process. Windows may
        // have a handler for its own.
        let base = crate::others::module(ctx.Rip);
        if !trace::enabled() && base != own_base() && base != COPIES.load(Ordering::Relaxed) {
            return CONTINUE_SEARCH;
        }
        let module = module_name(base);
        let line = format!(
            "[loader] fault in {module}+0x{:x} (process {}, signal {signal}), address \
             0x{address:x}: {}; code {:02x?}; copy of 0x{:x} bytes from 0x{:x} to 0x{:x}; {}\n",
            ctx.Rip.wrapping_sub(base),
            std::process::id(),
            crate::mm::describe(address),
            // SAFETY: the processor just read the code there; no instruction of a module is at its
            // very end.
            unsafe { crate::mem::slice(ctx.Rip, 8) },
            ctx.R8,
            ctx.Rdx,
            ctx.Rcx,
            callers(ctx)
        );
        trace::print(&line);
        return CONTINUE_SEARCH;
    }
    settle(ctx);
    // The one instruction the loader stepped over is what failed.
    if crate::mm::step_rwx() && !BOTH_STEP.take() {
        ctx.EFlags &= !delivery::TF;
    }
    let _d = threads::enter();
    let mut info = Info::new(signal, code, 0);
    info.value = address;
    delivery::fail(ctx, info);
    CONTINUE_EXECUTION
}

/// Where the image of the loader is.
fn own_base() -> u64 {
    // SAFETY: the base of the program itself.
    unsafe { GetModuleHandleW(std::ptr::null()) as u64 }
}

/// The library of the C runtime, where `memcpy` is.
static COPIES: AtomicU64 = AtomicU64::new(0);

/// The file name of the module loaded at `base`.
fn module_name(base: u64) -> String {
    let mut name = [0u16; 260];
    // SAFETY: a module that is loaded, whose code just ran, and a buffer of the length given.
    let len =
        unsafe { GetModuleFileNameW(base as *mut c_void, name.as_mut_ptr(), name.len() as u32) };
    let whole = String::from_utf16_lossy(&name[..(len as usize).min(name.len())]);
    whole.rsplit('\\').next().unwrap_or_default().to_string()
}

/// The loader's functions the thread of `ctx` was in, innermost first, as offsets in its image.
fn callers(ctx: &CONTEXT) -> String {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlLookupFunctionEntry(pc: u64, base: *mut u64, history: *mut c_void) -> *mut c_void;
        fn RtlVirtualUnwind(
            kind: u32,
            base: u64,
            pc: u64,
            entry: *mut c_void,
            ctx: *mut CONTEXT,
            data: *mut *mut c_void,
            frame: *mut u64,
            pointers: *mut c_void,
        ) -> *mut c_void;
    }
    // The stack may be the broken part: a fault in here ends the walk of the next one.
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::Relaxed) {
        return String::from("callers not known");
    }
    let mut at = *ctx;
    let own = own_base();
    let mut text = String::from("callers");
    for _ in 0..40 {
        let mut base = 0;
        // SAFETY: walks the thread's own live stack by the unwind tables of the modules on it; it
        // stops where there are none (guest code, the end of the stack).
        unsafe {
            let entry = RtlLookupFunctionEntry(at.Rip, &mut base, std::ptr::null_mut());
            if at.Rip == 0 || base == 0 || !threads::in_module(at.Rip) {
                break;
            }
            if base == own {
                text += &format!(" +0x{:x}", at.Rip - base);
            }
            if entry.is_null() {
                at.Rip = *(at.Rsp as *const u64);
                at.Rsp += 8;
                continue;
            }
            let (mut data, mut frame) = (std::ptr::null_mut(), 0);
            let null = std::ptr::null_mut();
            RtlVirtualUnwind(0, base, at.Rip, entry, &mut at, &mut data, &mut frame, null);
        }
    }
    text
}

/// Runs the effect of a rewritten site and positions Rip right after the original instruction.
fn trap(ctx: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    if ins.code() == Code::Jmp_rel32_64 {
        // The delivery point after a trampoline; the destination is where the syscall restarts.
        let restart = (signals::nr_interrupted(), ins.near_branch64());
        // The stub raised the int3 on the host stack.
        ctx.Rsp = crate::process::guest_rsp();
        ctx.Rip += 1;
        delivery::steps_again(ctx);
        if delivery::take_mark() {
            let _d = threads::enter();
            if !tracee::ever() {
                delivery::divert(ctx, Some(restart));
                return Ok(());
            }
            // Its tracer sees the program's code, not the stub.
            ctx.Rip = plain::guest(ctx.Rip);
            if tracee::deferred() {
                let nr = ctx.Rax;
                delivery::divert_call(ctx, nr);
            } else {
                delivery::divert(ctx, Some((restart.0, ctx.Rip - 2)));
            }
        }
        return Ok(());
    }
    if ins.code() == Code::Syscall {
        // An int3 of a stub was raised on the host stack.
        if ctx.Rsp == crate::process::host_rsp() {
            ctx.Rsp = crate::process::guest_rsp();
        }
        let nr = ctx.Rax;
        if tracee::active() && tracee::me() {
            let _d = threads::enter();
            ctx.Rip = match plain::guest(ins.ip()) {
                at if at == ins.ip() => at + 2,
                after => after,
            };
            delivery::divert_call(ctx, nr);
            return Ok(());
        }
        if nr == SYS_RT_SIGRETURN {
            let _d = threads::enter();
            delivery::do_return(ctx);
            if tracee::ever() {
                ctx.Rip = plain::enter(ctx.Rip);
            }
            // The restored mask may release more signals.
            if signals::delivery() {
                // `divert` reads the registers of the context itself.
                delivery::divert_in_back(ctx);
            } else {
                delivery::finish_return(ctx);
            }
            return Ok(());
        }
        crate::process::keep_guest_rsp(ctx.Rsp);
        let ret = match sys::thread_clone(ctx, ins.ip() + 2) {
            Some(r) => r,
            // Needs the guest's rsp, which only the context has.
            None if nr == SYS_SIGALTSTACK => delivery::sigaltstack(ctx.Rdi, ctx.Rsi, ctx.Rsp),
            None => sys::dispatch(ctx),
        };
        if let Some(destination) = sys::detour(nr, ret) {
            // The handler returns in a loader context, outside the guest's stack.
            (ctx.Rip, ctx.Rsp) = threads::context_host(destination);
            return Ok(());
        }
        let stack = process::take_stack_new();
        if stack != 0 {
            ctx.Rsp = stack;
        }
        // `syscall` convention: rcx receives the return rip and r11 the flags.
        ctx.Rcx = ins.ip() + 2;
        ctx.R11 = u64::from(ctx.EFlags);
        ctx.Rax = ret as u64;
        ctx.Rip = ins.ip() + 2;
        if delivery::take_mark() {
            let _d = threads::enter();
            delivery::divert(ctx, Some((nr, ins.ip())));
        }
        Ok(())
    } else {
        let _d = threads::enter();
        fsemu::emulate(ctx, ins)?;
        ctx.Rip = ins.ip() + ins.len() as u64;
        Ok(())
    }
}
