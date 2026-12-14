//! Vectored Exception Handler: catches the int3s planted by `rewrite` and
//! runs the matching syscall or fs: access, then resumes execution.
//! On x64 Windows reports `Rip` pointing at the int3 itself.

use crate::signals::{self, Info, delivery};
use crate::sites::Sites;
use crate::{fsemu, process, sys, threads, trace};
use iced_x86::{Code, Instruction};
use std::arch::asm;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, RwLock};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS,
};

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
const SYS_RT_SIGRETURN: u64 = 15;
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

/// execve: the old program's sites cease to exist, except those of the images that stay.
pub fn keep_sites(ranges: &[(u64, u64)]) {
    SITES.write().expect("sites table poisoned").keep(ranges);
}

/// Installs the handler (once, before jumping into the guest).
pub fn install() {
    INSTALL.call_once(|| {
        // SAFETY: the handler has the required signature and lives for the whole process.
        unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
    });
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
    if code == EXCEPTION_ACCESS_VIOLATION || code == EXCEPTION_IN_PAGE_ERROR {
        // SAFETY: on access faults the parameters are the type and the address.
        let (kind, addr) = unsafe {
            let e = &(*(*info).ExceptionRecord).ExceptionInformation;
            (e[0], e[1] as u64)
        };
        {
            let _d = threads::enter();
            if let Some(step) = crate::mm::missing_rwx(addr, kind, ctx.Rip) {
                // Write to the very page that is executing: an instruction with everything unprotected.
                if step {
                    ctx.EFlags |= 0x100;
                }
                return CONTINUE_EXECUTION;
            }
            if crate::mm::missing(addr) {
                return CONTINUE_EXECUTION;
            }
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
    if code == EXCEPTION_SINGLE_STEP && crate::mm::step_rwx() && !threads::interrupted() {
        ctx.EFlags &= !0x100;
        return CONTINUE_EXECUTION;
    }
    if code == EXCEPTION_SINGLE_STEP && threads::take_interruption() {
        ctx.EFlags &= !0x100;
        if threads::in_module(ctx.Rip) {
            // Already in loader code (a trampoline called): the return checks the mark.
            delivery::mark(true);
        } else if crate::rewrite::em_stub(ctx.Rip) {
            // In the middle of a trampoline: step one more instruction.
            ctx.EFlags |= 0x100;
            threads::new_interrupt();
        } else {
            let _d = threads::enter();
            delivery::divert(ctx, None);
        }
        return CONTINUE_EXECUTION;
    }
    let rip = ctx.Rip;
    match code {
        EXCEPTION_BREAKPOINT => {}
        EXCEPTION_SINGLE_STEP => {
            ctx.EFlags &= !0x100;
            return fail(ctx, signals::SIGTRAP, 2, rip);
        }
        EXCEPTION_ILLEGAL_INSTRUCTION => return fail(ctx, signals::SIGILL, 2, rip),
        EXCEPTION_INT_DIVIDE_BY_ZERO | EXCEPTION_INT_OVERFLOW => {
            return fail(ctx, signals::SIGFPE, 1, rip);
        }
        EXCEPTION_FLT_FIRST..=EXCEPTION_FLT_LAST | SSE_MULTIPLE | SSE_MULTIPLE_2 => {
            return fail(ctx, signals::SIGFPE, 3, rip);
        }
        EXCEPTION_PRIV_INSTRUCTION => return fail(ctx, signals::SIGSEGV, SI_KERNEL, 0),
        EXCEPTION_DATATYPE_MISALIGNMENT => return fail(ctx, signals::SIGBUS, 1, 0),
        _ => return CONTINUE_SEARCH,
    }
    let found = {
        let _d = threads::enter();
        SITES.read().ok().and_then(|s| s.get(ctx.Rip).copied())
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
        ctx.Rip += 1;
        return fail(ctx, signals::SIGTRAP, SI_KERNEL, 0);
    };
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
    // Single-step still pending on a syscall: the flag must not pass to a fork's child nor
    // to the emulation. The signal is left for the return.
    if site.code() == Code::Syscall && ctx.EFlags & 0x100 != 0 && threads::take_interruption() {
        ctx.EFlags &= !0x100;
        delivery::mark(true);
    }
    if let Err(e) = trap(ctx, &site) {
        eprintln!("[loader] {e} (at 0x{:x})", site.ip());
        std::process::exit(134);
    }
    CONTINUE_EXECUTION
}

/// Fault in the guest's own code: becomes a signal. A loader or Windows fault goes on.
fn fail(ctx: &mut CONTEXT, signal: u32, code: i32, address: u64) -> i32 {
    if threads::in_module(ctx.Rip) {
        return CONTINUE_SEARCH;
    }
    let _d = threads::enter();
    let mut info = Info::new(signal, code, 0);
    info.value = address;
    delivery::fail(ctx, info);
    CONTINUE_EXECUTION
}

/// Runs the effect of a rewritten site and positions Rip right after the original instruction.
fn trap(ctx: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    if ins.code() == Code::Jmp_rel32_64 {
        // The delivery point after a trampoline; the destination is where the syscall restarts.
        let restart = (signals::nr_interrupted(), ins.near_branch64());
        ctx.Rip += 1;
        if delivery::take_mark() {
            let _d = threads::enter();
            delivery::divert(ctx, Some(restart));
        }
        return Ok(());
    }
    if ins.code() == Code::Syscall {
        const SYS_SIGALTSTACK: u64 = 131;
        let nr = ctx.Rax;
        if nr == SYS_RT_SIGRETURN {
            let _d = threads::enter();
            delivery::do_return(ctx);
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
