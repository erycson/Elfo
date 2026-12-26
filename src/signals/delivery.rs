//! Delivery as in the kernel: a frame on the guest stack (restorer, ucontext, siginfo, x87/SSE
//! state), the handler runs as ordinary guest code and `rt_sigreturn` restores the
//! registers from the ucontext.
//!
//! Windows builds the exception record right below rsp, so the frame cannot be written
//! from inside the VEH: the context is saved, and assembly happens on the Windows thread's stack.

use super::{Info, SA_NODEFER, SA_ONSTACK, SA_RESETHAND, SA_RESTART, SIGTRAP};
use crate::ptrace::frame::{self, ORIG};
use crate::ptrace::tracee;
use crate::rewrite::plain;
use crate::sys::errno::{EINTR, EINVAL, ENOMEM, ENOSYS, EPERM, ERESTART};
use crate::{mem, process, sys, threads};
use std::cell::{Cell, UnsafeCell};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;
use windows_sys::Win32::System::Threading::TlsAlloc;

/// CONTEXT_AMD64 with control, integers, segments and floating point.
const CONTEXT_FULL: u32 = 0x0010_000F;
const SS_ONSTACK: u64 = 1;
const SS_DISABLE: u64 = 2;
const MINSIGSTKSZ: u64 = 2048;
const FRAME: u64 = 8 + 304 + 128;
const FPSTATE: usize = 512;
/// Linux XSTATE area: fxsave, 64-byte header, upper halves of the YMM and the end marker.
const YMM: usize = 256;
pub const XSTATE: usize = FPSTATE + 64 + YMM;
const XSTATE_MARK_START: u32 = 0x4650_5853;
const XSTATE_MARK_END: u32 = 0x4650_5845;
/// x87 | SSE | AVX.
pub const XFEATURES: u64 = 7;
const XSTATE_AVX: u32 = 2;
const CONTEXT_XSTATE: u32 = 0x0010_0040;
/// The system calls that need all the registers.
pub const SYS_RT_SIGRETURN: u64 = 15;
pub const SYS_SIGALTSTACK: u64 = 131;
const SYS_CLONE: i64 = 56;
const SYS_EXECVE: i64 = 59;
const SYS_EXIT: u64 = 60;
const SYS_EXIT_GROUP: u64 = 231;
const TRAP_BRKPT: i32 = 1;
const RED_ZONE: u64 = 128;
/// Flags the guest may change through the ucontext (the others belong to the processor/system).
pub const USER_FLAGS: u32 = 0x0004_0DD5;
const DF: u32 = 0x400;
/// Trap after the next instruction, and the one that lets it pass a breakpoint of the processor.
pub const TF: u32 = 0x100;
pub const RF: u32 = 0x1_0000;

#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Records(pub CONTEXT);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocateXStateFeature(context: *const CONTEXT, feature: u32, len: *mut u32) -> *const u8;
    fn GetXStateFeaturesMask(context: *const CONTEXT, mask: *mut u64) -> i32;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlRestoreContext(context: *const CONTEXT, registry: *const c_void) -> !;
}

thread_local! {
    static STORED: UnsafeCell<Records> = const {
        // SAFETY: a zeroed CONTEXT is a valid value.
        UnsafeCell::new(unsafe { std::mem::zeroed() })
    };
    /// Interrupted syscall: (number, address that runs it again).
    static RESTART: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
    /// The system call of a traced thread, still to be done.
    static CALL: Cell<Option<u64>> = const { Cell::new(None) };
    /// The thread starts a program, which its tracer is to see as the end of `execve`.
    static STARTS: Cell<bool> = const { Cell::new(false) };
    /// The program steps through its code and made a system call, which counts as one step.
    static STEPS: Cell<bool> = const { Cell::new(false) };
    /// The tracer has the thread do one instruction. Would it trap after it by itself?
    static ONE_STEP: Cell<Option<bool>> = const { Cell::new(None) };
    /// The processor stopped it before an instruction, which is to be done now.
    static PASSES: Cell<bool> = const { Cell::new(false) };
    /// Signal from a synchronous fault, delivered before the pending ones.
    static FAIL: Cell<Option<Info>> = const { Cell::new(None) };
    /// Upper halves of the guest's YMM: on delivery, the interrupted ones; on rt_sigreturn, the
    /// ones coming back. `None` without AVX.
    static HIGH: Cell<Option<[u8; YMM]>> = const { Cell::new(None) };
    /// sigaltstack: (base, flags, size).
    static ALTERNATIVE: Cell<(u64, u64, u64)> = const { Cell::new((0, SS_DISABLE, 0)) };
}

/// Offset in the TEB of the "there is something to deliver" mark, tested by the trampoline on return.
pub fn teb_delivery() -> u32 {
    static SLOT: OnceLock<u32> = OnceLock::new();
    *SLOT.get_or_init(|| {
        // SAFETY: no preconditions.
        let i = unsafe { TlsAlloc() };
        assert!(i < 64, "no TLS slot in the TEB");
        // TEB64.TlsSlots
        0x1480 + 8 * i
    })
}

pub fn mark(v: bool) {
    let off = u64::from(teb_delivery());
    // SAFETY: the TLS slot belongs to the loader.
    unsafe {
        std::arch::asm!("mov qword ptr gs:[{o}], {v}", o = in(reg) off, v = in(reg) u64::from(v),
            options(nostack, preserves_flags));
    }
}

/// Is there something to deliver on this thread? Clears the mark.
pub fn take_mark() -> bool {
    let off = u64::from(teb_delivery());
    let v: u64;
    // SAFETY: the TLS slot belongs to the loader.
    unsafe {
        std::arch::asm!("xor {v:e}, {v:e}", "xchg {v}, qword ptr gs:[{o}]",
            v = out(reg) v, o = in(reg) off, options(nostack));
    }
    v != 0
}

/// A thread that traps after each instruction got to the loader, in a system call: it goes on without
/// that, and has it back when the call is over ([`steps_again`]).
pub fn steps_in(ctx: &mut CONTEXT) {
    ctx.EFlags &= !TF;
    STEPS.set(true);
    mark(true);
}

/// The end of a call: traps after the next instruction, if it did before.
pub fn steps_again(ctx: &mut CONTEXT) {
    if STEPS.take() {
        ctx.EFlags |= TF;
        ctx.R11 |= u64::from(TF);
    }
}

pub fn has_avx() -> bool {
    std::arch::is_x86_feature_detected!("avx")
}

/// The upper halves of the YMM the program goes on with.
pub fn high() -> Option<[u8; YMM]> {
    HIGH.get()
}

pub fn set_high(v: [u8; YMM]) {
    HIGH.set(Some(v));
}

/// Upper halves of the YMM in an exception context (zero if the processor has them in the
/// initial state).
fn high_of(ctx: &CONTEXT) -> Option<[u8; YMM]> {
    if !has_avx() || ctx.ContextFlags & CONTEXT_XSTATE != CONTEXT_XSTATE {
        return None;
    }
    let mut present = 0;
    let mut v = [0u8; YMM];
    let mut len = 0;
    // SAFETY: exception context with an XSTATE area.
    unsafe {
        if GetXStateFeaturesMask(ctx, &mut present) == 0 {
            return None;
        }
        let p = LocateXStateFeature(ctx, XSTATE_AVX, &mut len);
        if present & (1 << XSTATE_AVX) != 0 && !p.is_null() && len as usize >= YMM {
            std::ptr::copy_nonoverlapping(p, v.as_mut_ptr(), YMM);
        }
    }
    Some(v)
}

/// Puts the upper halves into the registers. Only XMM/YMM change, and `RtlRestoreContext` restores the XMM
/// with instructions that preserve the upper half.
#[target_feature(enable = "avx")]
unsafe fn load_high(p: *const u8) {
    // SAFETY: 256 readable bytes at `p`.
    unsafe {
        std::arch::asm!(
            "vinsertf128 ymm0, ymm0, [{p}], 1",
            "vinsertf128 ymm1, ymm1, [{p} + 16], 1",
            "vinsertf128 ymm2, ymm2, [{p} + 32], 1",
            "vinsertf128 ymm3, ymm3, [{p} + 48], 1",
            "vinsertf128 ymm4, ymm4, [{p} + 64], 1",
            "vinsertf128 ymm5, ymm5, [{p} + 80], 1",
            "vinsertf128 ymm6, ymm6, [{p} + 96], 1",
            "vinsertf128 ymm7, ymm7, [{p} + 112], 1",
            "vinsertf128 ymm8, ymm8, [{p} + 128], 1",
            "vinsertf128 ymm9, ymm9, [{p} + 144], 1",
            "vinsertf128 ymm10, ymm10, [{p} + 160], 1",
            "vinsertf128 ymm11, ymm11, [{p} + 176], 1",
            "vinsertf128 ymm12, ymm12, [{p} + 192], 1",
            "vinsertf128 ymm13, ymm13, [{p} + 208], 1",
            "vinsertf128 ymm14, ymm14, [{p} + 224], 1",
            "vinsertf128 ymm15, ymm15, [{p} + 240], 1",
            p = in(reg) p,
            options(nostack, readonly, preserves_flags),
        );
    }
}

/// The program loaded its flags in the instruction its tracer had it do, with this trap flag.
pub fn steps_itself(own: bool) {
    if ONE_STEP.get().is_some() {
        ONE_STEP.set(Some(own));
    }
}

/// The thread stopped before an instruction that it does when it goes on.
pub fn passes() {
    PASSES.set(true);
}

/// The trap flag was of the tracer, and not of the program.
fn step_over(ctx: &mut CONTEXT) {
    if ONE_STEP.take() == Some(false) {
        ctx.EFlags &= !TF;
    }
}

/// The thread goes on in the program to do one instruction of it.
fn one_step(ctx: &mut CONTEXT) {
    crate::mm::outside::undo(ctx.Rip);
    ONE_STEP.set(Some(ctx.EFlags & TF != 0));
    ctx.EFlags |= TF;
    crate::veh::steps_from(ctx.Rip, ctx.Rsp);
}

/// Makes an exception's context continue in signal delivery, off the guest stack.
/// `restart` applies when the syscall is one to do again (by `ctx.Rax`).
pub fn divert(ctx: &mut CONTEXT, restart: Option<(u64, u64)>) {
    mark(false);
    step_over(ctx);
    ORIG.set(restart.map_or(-1, |(nr, _)| nr as i64));
    RESTART.set(restart.and_then(|(nr, ip)| Some((sys::again(nr, ctx.Rax as i64)?, ip))));
    HIGH.set(high_of(ctx));
    keep(ctx);
    // The program steps through its own code, not through the loader's.
    ctx.EFlags &= !TF;
    (ctx.Rip, ctx.Rsp) = threads::context_host(dispatch);
}

/// The same for the system call `nr` of a traced thread, which is done there, between the stops.
/// `ctx` is as the processor leaves it, after the instruction.
pub fn divert_call(ctx: &mut CONTEXT, nr: u64) {
    step_over(ctx);
    ctx.Rcx = ctx.Rip;
    ctx.R11 = u64::from(ctx.EFlags);
    process::keep_guest_rsp(ctx.Rsp);
    divert(ctx, None);
    ORIG.set(nr as i64);
    CALL.set(Some(nr));
}

/// Signal released by the mask that rt_sigreturn restored: the upper halves to save in the new
/// frame are the ones that just left the previous frame.
pub fn divert_in_back(ctx: &mut CONTEXT) {
    let high = HIGH.get();
    divert(ctx, None);
    if high.is_some() {
        HIGH.set(high);
    }
}

fn keep(ctx: &CONTEXT) {
    // SAFETY: only this thread touches its own buffer, and `dispatch` has not run yet.
    STORED.with(|g| unsafe {
        (*g.get()).0 = *ctx;
        // The copy does not carry the XSTATE area that the exception context may advertise.
        (*g.get()).0.ContextFlags = CONTEXT_FULL;
    });
}

/// Like `divert`, for a fault in the code itself (SIGSEGV, SIGFPE...). An ignored or
/// blocked signal on a fault kills the process, as on Linux.
pub fn fail(ctx: &mut CONTEXT, info: Info) {
    let action = super::action(info.signal);
    crate::trace!(
        "{}.{} fault: signal {} code {} at {:#x} ({}), rsp {:#x}, rbp {:#x}, value {:#x}, handler {:#x}",
        crate::tree::my(),
        threads::gettid(),
        info.signal,
        info.code,
        ctx.Rip,
        crate::mm::place(ctx.Rip),
        ctx.Rsp,
        ctx.Rbp,
        info.value,
        action[0]
    );
    let forced = action[0] <= super::SIG_IGN || super::mask() & super::bit(info.signal) != 0;
    if forced && tracee::active() && tracee::me() {
        insist(&info);
    } else if forced {
        crate::trace!(
            "{} {} dies of signal {} at rip 0x{:x} rsp 0x{:x}, address 0x{:x}: {}",
            if process::cloned() {
                "process"
            } else {
                "the first process,"
            },
            std::process::id(),
            info.signal,
            ctx.Rip,
            ctx.Rsp,
            info.value,
            crate::mm::describe(info.value)
        );
        process::die_by_signal(info.signal);
    }
    FAIL.set(Some(info));
    divert(ctx, None);
}

/// Already on the host stack: builds one frame per deliverable signal and returns to the guest.
extern "win64" fn dispatch() -> ! {
    // SAFETY: filled in by `divert`, on this thread.
    let mut r: Records = STORED.with(|g| unsafe { *g.get() });
    if CALL.take().is_some() {
        run_call(&mut r.0);
    }
    {
        let _d = threads::enter();
        if STARTS.take() {
            frame::show(&mut r.0);
            tracee::program_starts();
            end_call(&r.0);
        }
        mount_pending(&mut r.0);
        if tracee::steps() {
            one_step(&mut r.0);
        } else if tracee::ever() {
            r.0.Rip = plain::enter(r.0.Rip);
        }
    }
    // It may have been let go in a stop of the process.
    drop(threads::enter());
    if PASSES.take() {
        r.0.EFlags |= RF;
    } else {
        crate::breakpoints::heed(&mut r.0);
    }
    if threads::end_now() {
        threads::goes_for_host(threads::end);
    }
    // The handler starts and the program continues with these registers.
    restore(&r)
}

/// The end of a system call, which may be the one instruction the tracer wanted done.
fn end_call(ctx: &CONTEXT) {
    if tracee::call_ends() {
        let mut info = Info::new(SIGTRAP, TRAP_BRKPT, 0);
        info.value = ctx.Rip;
        insist(&info);
        FAIL.set(Some(info));
    }
}

/// A signal that is delivered even if it is blocked or ignored, and ends the process then, once its
/// tracer has seen it (`force_sig_info`).
fn insist(info: &Info) {
    if super::action(info.signal)[0] <= super::SIG_IGN
        || super::mask() & super::bit(info.signal) != 0
    {
        super::forget_action(info.signal);
        super::define_mask(super::mask() & !super::bit(info.signal));
    }
}

/// The system call in `orig_rax`, for a thread that is traced, or was when it made it.
fn run_call(ctx: &mut CONTEXT) {
    ctx.Rax = -ENOSYS as u64;
    let skipped = {
        let _d = threads::enter();
        frame::show(ctx);
        tracee::call_starts()
    };
    let nr = ORIG.get() as u64;
    if skipped || nr == u64::MAX {
        // What the tracer left is the answer.
    } else if nr == SYS_RT_SIGRETURN {
        let _d = threads::enter();
        do_return(ctx);
        ctx.Rip = plain::guest(ctx.Rip);
        ORIG.set(-1);
    } else {
        if matches!(nr, SYS_EXIT | SYS_EXIT_GROUP) {
            let _d = threads::enter();
            tracee::exits((ctx.Rdi as u32 & 0xff) << 8);
        }
        let birth = tracee::makes(nr, ctx.Rdi);
        let mut with = Records(*ctx);
        with.0.Rax = nr;
        // Where a new thread starts, in the code that runs.
        let after = plain::enter(ctx.Rip);
        let ret = match sys::thread_clone(&with.0, after) {
            Some(r) => r,
            None if nr == SYS_SIGALTSTACK => sigaltstack(ctx.Rdi, ctx.Rsi, ctx.Rsp),
            None => sys::dispatch(&with.0),
        };
        if let Some(destination) = sys::detour(nr, ret) {
            threads::goes_for_host(destination);
        }
        let stack = process::take_stack_new();
        if stack != 0 {
            ctx.Rsp = stack;
        }
        if let Some(b) = birth {
            let _d = threads::enter();
            tracee::made(b, ret);
        }
        ctx.Rax = ret as u64;
    }
    let _d = threads::enter();
    if tracee::active() {
        frame::show(ctx);
        end_call(ctx);
    }
    RESTART.set(tracee::again(ctx));
    // What the call left to be delivered is seen to right after.
    mark(false);
}

/// Starts a program at `entry`, with its stack at `sp`, once what is pending is delivered. Off the
/// guest's stack.
pub fn begin(entry: u64, sp: u64) -> ! {
    // SAFETY: a zeroed CONTEXT is a valid value.
    let mut r: Records = unsafe { std::mem::zeroed() };
    r.0.ContextFlags = CONTEXT_FULL;
    (r.0.Rip, r.0.Rsp, r.0.EFlags) = (entry, sp, 0x202);
    (r.0.SegCs, r.0.SegSs) = (0x33, 0x2b);
    r.0.MxCsr = 0x1F80;
    // SAFETY: the state is only integers.
    let state = unsafe { &mut r.0.Anonymous.FltSave };
    (state.ControlWord, state.MxCsr, state.MxCsr_Mask) = (0x37F, 0x1F80, 0xFFFF);
    STARTS.set(true);
    go(r, SYS_EXECVE)
}

/// Starts a new thread, which is traced, with these registers. Off the guest's stack.
pub fn born(ctx: &CONTEXT) -> ! {
    let mut r = Records(*ctx);
    r.0.Rip = plain::guest(r.0.Rip);
    go(r, SYS_CLONE)
}

/// The end of the system call `nr`, in a thread that did not start it.
fn go(r: Records, nr: i64) -> ! {
    RESTART.set(None);
    ORIG.set(nr);
    HIGH.set(None);
    mark(false);
    // SAFETY: only this thread touches its own buffer.
    STORED.with(|g| unsafe { *g.get() = r });
    threads::goes_for_host(dispatch)
}

/// Return from rt_sigreturn with AVX: already on the host stack, restores everything.
extern "win64" fn back() -> ! {
    // SAFETY: filled in by `do_return`, on this thread.
    let r: Records = STORED.with(|g| unsafe { *g.get() });
    restore(&r)
}

fn restore(r: &Records) -> ! {
    if let Some(v) = HIGH.take() {
        // SAFETY: there is only `Some` when the processor has AVX.
        unsafe { load_high(v.as_ptr()) };
    }
    // SAFETY: guest context captured by an exception, with rip and rsp adjusted.
    unsafe { RtlRestoreContext(&r.0, std::ptr::null()) }
}

fn mount_pending(ctx: &mut CONTEXT) {
    let mut restart = RESTART.take();
    // The mask the oldest frame restores: the one from before a sigsuspend/ppoll, if any.
    let mut restore = super::mask_previous();
    let mut fail = FAIL.take();
    threads::heeds();
    loop {
        if tracee::active() {
            frame::show(ctx);
            if tracee::stop_for_traps() {
                restart = tracee::again(ctx);
                continue;
            }
        }
        let forced = fail.is_some();
        let mut info = match fail.take() {
            Some(i) => i,
            None => match super::next() {
                Some(i) => i,
                None => break,
            },
        };
        if tracee::active() && tracee::me() {
            frame::show(ctx);
            let goes_on = tracee::stop_for_signal(info);
            restart = tracee::again(ctx);
            match goes_on {
                Some(i) => info = i,
                None => continue,
            }
        }
        let action = super::action(info.signal);
        if action[0] <= super::SIG_IGN {
            if forced {
                tracee::exits(info.signal);
                process::die_by_signal(info.signal);
            }
            super::without_handler(info, action[0]);
            continue;
        }
        let [handler, flags, restorer, mask] = action;
        if flags & SA_RESETHAND != 0 {
            super::forget_action(info.signal);
        }
        if let Some((nr, ip)) = restart.take() {
            if flags & SA_RESTART != 0 && ctx.Rax as i64 == -ERESTART {
                (ctx.Rax, ctx.Rip) = (nr, ip);
            } else {
                ctx.Rax = -EINTR as u64;
            }
        }
        let old = restore.take().unwrap_or_else(super::mask);
        mount(ctx, info, handler, flags, restorer, old);
        let own = if flags & SA_NODEFER != 0 {
            0
        } else {
            super::bit(info.signal)
        };
        super::define_mask(super::mask() | mask | own);
        if tracee::steps() {
            frame::show(ctx);
            tracee::handler_starts();
        }
    }
    // Nothing ran: the syscall restarts and the temporary mask goes away.
    if let Some((nr, ip)) = restart {
        (ctx.Rax, ctx.Rip) = (nr, ip);
    }
    if let Some(m) = restore {
        super::define_mask(m);
    }
}

fn in_alternative(rsp: u64, (base, flags, size): (u64, u64, u64)) -> bool {
    flags & SS_DISABLE == 0 && rsp > base && rsp <= base + size
}

/// Writes the frame and points `ctx` at the handler.
fn mount(ctx: &mut CONTEXT, info: Info, handler: u64, flags: u64, restorer: u64, mask_old: u64) {
    let alt = ALTERNATIVE.get();
    let alt_inside = in_alternative(ctx.Rsp, alt);
    let sp = if flags & SA_ONSTACK != 0 && alt.1 & SS_DISABLE == 0 && !alt_inside {
        alt.0 + alt.2
    } else {
        ctx.Rsp - RED_ZONE
    };
    let high = HIGH.get();
    let size_fp = if high.is_some() { XSTATE + 4 } else { FPSTATE };
    let fp = (sp - size_fp as u64) & !63;
    let base = ((fp - FRAME) & !15) - 8;
    let uc = base + 8;
    let si = uc + 304;
    // SAFETY: area of the guest stack below its rsp (or the alternate stack).
    let frame = unsafe { mem::slice_mut(base, (fp - base) as usize + size_fp) };
    frame.fill(0);
    let mut put = |address: u64, v: u64| {
        let k = (address - base) as usize;
        frame[k..k + 8].copy_from_slice(&v.to_le_bytes());
    };
    put(base, restorer);
    // uc_stack
    put(uc + 16, alt.0);
    put(uc + 24, if alt_inside { SS_ONSTACK } else { alt.1 });
    put(uc + 32, alt.2);
    let regs = [
        ctx.R8,
        ctx.R9,
        ctx.R10,
        ctx.R11,
        ctx.R12,
        ctx.R13,
        ctx.R14,
        ctx.R15,
        ctx.Rdi,
        ctx.Rsi,
        ctx.Rbp,
        ctx.Rbx,
        ctx.Rdx,
        ctx.Rax,
        ctx.Rcx,
        ctx.Rsp,
        ctx.Rip,
        u64::from(ctx.EFlags),
    ];
    for (i, v) in regs.into_iter().enumerate() {
        put(uc + 40 + 8 * i as u64, v);
    }
    // cs, gs, fs, ss
    put(uc + 40 + 144, 0x33 | 0x2b << 48);
    put(uc + 40 + 168, mask_old);
    if matches!(info.signal, 7 | 11) {
        put(uc + 40 + 176, info.value);
    }
    put(uc + 224, fp);
    put(uc + 296, mask_old);
    for (i, v) in tracee::info_of(&info).as_chunks::<8>().0.iter().enumerate() {
        put(si + 8 * i as u64, u64::from_le_bytes(*v));
    }
    // SAFETY: FltSave has the 512 bytes of the fxsave format.
    let state = unsafe {
        std::slice::from_raw_parts((&raw const ctx.Anonymous.FltSave).cast::<u8>(), FPSTATE)
    };
    let area = &mut frame[(fp - base) as usize..];
    area[..FPSTATE].copy_from_slice(state);
    if let Some(v) = high {
        // struct _fpx_sw_bytes, in the free tail of the fxsave.
        area[464..468].copy_from_slice(&XSTATE_MARK_START.to_le_bytes());
        area[468..472].copy_from_slice(&(XSTATE as u32 + 4).to_le_bytes());
        area[472..480].copy_from_slice(&XFEATURES.to_le_bytes());
        area[480..484].copy_from_slice(&(XSTATE as u32).to_le_bytes());
        area[FPSTATE..FPSTATE + 8].copy_from_slice(&XFEATURES.to_le_bytes());
        area[FPSTATE + 64..XSTATE].copy_from_slice(&v);
        area[XSTATE..XSTATE + 4].copy_from_slice(&XSTATE_MARK_END.to_le_bytes());
        // uc_flags = UC_FP_XSTATE
        frame[(uc - base) as usize] = 1;
    }

    ctx.Rip = handler;
    ctx.Rsp = base;
    ctx.Rdi = u64::from(info.signal);
    ctx.Rsi = si;
    ctx.Rdx = uc;
    ctx.Rax = 0;
    ctx.EFlags &= !(DF | TF | RF);
}

/// rt_sigreturn: rsp points to the ucontext (the restorer already left through the handler's `ret`). With
/// AVX the rest of the return goes through the host stack; with no new signals, `ctx` is diverted there.
pub fn do_return(ctx: &mut CONTEXT) {
    HIGH.set(None);
    let uc = ctx.Rsp;
    // SAFETY: frame built by `mount`, possibly changed by the handler.
    let read = |off: u64| unsafe { mem::read(uc + off, 8) };
    let r: [u64; 18] = std::array::from_fn(|i| read(40 + 8 * i as u64));
    [
        ctx.R8, ctx.R9, ctx.R10, ctx.R11, ctx.R12, ctx.R13, ctx.R14, ctx.R15, ctx.Rdi, ctx.Rsi,
        ctx.Rbp, ctx.Rbx, ctx.Rdx, ctx.Rax, ctx.Rcx, ctx.Rsp, ctx.Rip,
    ] = r[..17].try_into().expect("17 registers");
    ctx.EFlags = (ctx.EFlags & !USER_FLAGS) | (r[17] as u32 & USER_FLAGS);
    let fp = read(224);
    if fp != 0 {
        // SAFETY: 512-byte fpstate; MXCSR is masked to avoid #GP on restore.
        unsafe {
            let destination = (&raw mut ctx.Anonymous.FltSave).cast::<u8>();
            std::ptr::copy_nonoverlapping(fp as *const u8, destination, FPSTATE);
            ctx.Anonymous.FltSave.MxCsr &= 0xFFFF;
            ctx.MxCsr = ctx.Anonymous.FltSave.MxCsr;
            let mark = std::ptr::read_unaligned((fp + 464) as *const u32);
            if mark == XSTATE_MARK_START && has_avx() {
                let mut v = [0u8; YMM];
                std::ptr::copy_nonoverlapping(
                    (fp as usize + FPSTATE + 64) as *const u8,
                    v.as_mut_ptr(),
                    YMM,
                );
                HIGH.set(Some(v));
            }
        }
    }
    super::define_mask(read(296));
}

/// After `do_return`: restores the upper halves of the YMM, which the exception context does not carry.
pub fn finish_return(ctx: &mut CONTEXT) {
    let high = HIGH.get();
    if high.is_some() {
        keep(ctx);
        (ctx.Rip, ctx.Rsp) = threads::context_host(back);
    }
}

/// On execve the new program starts without an alternate stack.
pub fn no_exec() {
    STEPS.set(false);
    ALTERNATIVE.set((0, SS_DISABLE, 0));
    mark(false);
}

/// sigaltstack(ss, old_ss). `rsp` is the guest's: inside the alternate stack it does not change.
pub fn sigaltstack(new: u64, old: u64, rsp: u64) -> i64 {
    let current = ALTERNATIVE.get();
    let inside = in_alternative(rsp, current);
    let request = (new != 0).then(|| {
        // SAFETY: the guest's stack_t: ss_sp, ss_flags (int), ss_size.
        unsafe {
            (
                mem::read(new, 8),
                mem::read(new + 8, 4),
                mem::read(new + 16, 8),
            )
        }
    });
    if old != 0 {
        // SAFETY: the guest's stack_t.
        unsafe {
            mem::write(old, 8, current.0);
            mem::write(old + 8, 8, if inside { SS_ONSTACK } else { current.1 });
            mem::write(old + 16, 8, current.2);
        }
    }
    if let Some((base, flags, size)) = request {
        if inside {
            return -EPERM;
        }
        const SS_AUTODISARM: u64 = 1 << 31;
        match flags & !SS_AUTODISARM {
            SS_DISABLE => ALTERNATIVE.set((0, SS_DISABLE, 0)),
            0 | SS_ONSTACK => {
                if size < MINSIGSTKSZ {
                    return -ENOMEM;
                }
                crate::mm::commit_stack(base.saturating_add(size), size);
                ALTERNATIVE.set((base, 0, size));
            }
            _ => return -EINVAL,
        }
    }
    0
}
