//! Entrega como no kernel: um frame na pilha do convidado (restorer, ucontext, siginfo, estado
//! x87/SSE), o handler roda como código comum do convidado e `rt_sigreturn` repõe os
//! registradores do ucontext.
//!
//! O Windows monta o registro de exceção logo abaixo do rsp, então o frame não pode ser escrito
//! de dentro do VEH: o contexto é guardado, e a montagem acontece na pilha da thread do Windows.

use super::{Info, SA_NODEFER, SA_ONSTACK, SA_RESETHAND, SA_RESTART};
use crate::sys::errno::{EINTR, EINVAL, ENOMEM, EPERM, ERESTART};
use crate::{mem, process, threads};
use std::cell::{Cell, UnsafeCell};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;
use windows_sys::Win32::System::Threading::TlsAlloc;

/// CONTEXT_AMD64 com controle, inteiros, segmentos e ponto flutuante.
const CONTEXT_FULL: u32 = 0x0010_000F;
const SS_ONSTACK: u64 = 1;
const SS_DISABLE: u64 = 2;
const MINSIGSTKSZ: u64 = 2048;
const FRAME: u64 = 8 + 304 + 128;
const FPSTATE: usize = 512;
/// Área XSTATE do Linux: fxsave, cabeçalho de 64 bytes, metades altas dos YMM e a marca do fim.
const YMM: usize = 256;
const XSTATE: usize = FPSTATE + 64 + YMM;
const XSTATE_MARK_START: u32 = 0x4650_5853;
const XSTATE_MARK_END: u32 = 0x4650_5845;
/// x87 | SSE | AVX.
const XFEATURES: u64 = 7;
const XSTATE_AVX: u32 = 2;
const CONTEXT_XSTATE: u32 = 0x0010_0040;
const RED_ZONE: u64 = 128;
/// Flags que o convidado pode mudar pelo ucontext (as demais são do processador/sistema).
const USER_FLAGS: u32 = 0x0004_0DD5;
const DF: u32 = 0x400;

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
        // SAFETY: CONTEXT zerada é um valor válido.
        UnsafeCell::new(unsafe { std::mem::zeroed() })
    };
    /// Syscall interrompida: (número, endereço que a executa de novo).
    static RESTART: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
    /// Sinal de uma falha síncrona, entregue antes dos pendentes.
    static FAIL: Cell<Option<Info>> = const { Cell::new(None) };
    /// Metades altas dos YMM do convidado: na entrega, as interrompidas; no rt_sigreturn, as
    /// que voltam. `None` sem AVX.
    static HIGH: Cell<Option<[u8; YMM]>> = const { Cell::new(None) };
    /// sigaltstack: (base, flags, tamanho).
    static ALTERNATIVE: Cell<(u64, u64, u64)> = const { Cell::new((0, SS_DISABLE, 0)) };
}

/// Deslocamento no TEB da marca "há o que entregar", testada pelo trampolim na volta.
pub fn teb_delivery() -> u32 {
    static SLOT: OnceLock<u32> = OnceLock::new();
    *SLOT.get_or_init(|| {
        // SAFETY: sem pré-condições.
        let i = unsafe { TlsAlloc() };
        assert!(i < 64, "sem slot de TLS no TEB");
        // TEB64.TlsSlots
        0x1480 + 8 * i
    })
}

pub fn mark(v: bool) {
    let off = u64::from(teb_delivery());
    // SAFETY: o slot de TLS é do loader.
    unsafe {
        std::arch::asm!("mov qword ptr gs:[{o}], {v}", o = in(reg) off, v = in(reg) u64::from(v),
            options(nostack, preserves_flags));
    }
}

/// Há algo a entregar nesta thread? Zera a marca.
pub fn take_mark() -> bool {
    let off = u64::from(teb_delivery());
    let v: u64;
    // SAFETY: o slot de TLS é do loader.
    unsafe {
        std::arch::asm!("xor {v:e}, {v:e}", "xchg {v}, qword ptr gs:[{o}]",
            v = out(reg) v, o = in(reg) off, options(nostack));
    }
    v != 0
}

fn has_avx() -> bool {
    std::arch::is_x86_feature_detected!("avx")
}

/// Metades altas dos YMM num contexto de exceção (zeradas se o processador as tem no estado
/// inicial).
fn high_of(ctx: &CONTEXT) -> Option<[u8; YMM]> {
    if !has_avx() || ctx.ContextFlags & CONTEXT_XSTATE != CONTEXT_XSTATE {
        return None;
    }
    let mut present = 0;
    let mut v = [0u8; YMM];
    let mut len = 0;
    // SAFETY: contexto de exceção com área XSTATE.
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

/// Põe as metades altas nos registradores. Só XMM/YMM mudam, e `RtlRestoreContext` repõe os XMM
/// com instruções que preservam a metade alta.
#[target_feature(enable = "avx")]
unsafe fn load_high(p: *const u8) {
    // SAFETY: 256 bytes legíveis em `p`.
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

/// Faz o contexto de uma exceção continuar na entrega de sinais, fora da pilha do convidado.
/// `restart` vale quando a syscall devolveu ERESTART (em `ctx.Rax`).
pub fn divert(ctx: &mut CONTEXT, restart: Option<(u64, u64)>) {
    mark(false);
    // Um passo único pendente não pode seguir para dentro do handler.
    ctx.EFlags &= !0x100;
    RESTART.set(restart.filter(|_| ctx.Rax as i64 == -ERESTART));
    HIGH.set(high_of(ctx));
    keep(ctx);
    (ctx.Rip, ctx.Rsp) = threads::context_host(dispatch);
}

/// Sinal liberado pela máscara que o rt_sigreturn repôs: as metades altas a salvar no novo
/// frame são as que acabaram de sair do frame anterior.
pub fn divert_in_back(ctx: &mut CONTEXT) {
    let high = HIGH.get();
    divert(ctx, None);
    if high.is_some() {
        HIGH.set(high);
    }
}

fn keep(ctx: &CONTEXT) {
    // SAFETY: só esta thread toca o próprio buffer, e `dispatch` ainda não rodou.
    STORED.with(|g| unsafe {
        (*g.get()).0 = *ctx;
        // A cópia não leva a área XSTATE que o contexto da exceção possa anunciar.
        (*g.get()).0.ContextFlags = CONTEXT_FULL;
    });
}

/// Como `divert`, para uma falha do próprio código (SIGSEGV, SIGFPE...). Sinal ignorado ou
/// bloqueado numa falha mata o processo, como no Linux.
pub fn fail(ctx: &mut CONTEXT, info: Info) {
    let action = super::action(info.signal);
    if action[0] <= super::SIG_IGN || super::mask() & super::bit(info.signal) != 0 {
        process::die_by_signal(info.signal);
    }
    FAIL.set(Some(info));
    divert(ctx, None);
}

/// Já na pilha do host: monta um frame por sinal entregável e volta ao convidado.
extern "win64" fn dispatch() -> ! {
    // SAFETY: preenchido por `divert`, nesta thread.
    let mut r: Records = STORED.with(|g| unsafe { *g.get() });
    {
        let _d = threads::enter();
        mount_pending(&mut r.0);
    }
    if threads::end_now() {
        threads::goes_for_host(threads::end);
    }
    // O handler começa e o programa continua com estes registradores.
    restore(&r)
}

/// Volta do rt_sigreturn com AVX: já na pilha do host, repõe tudo.
extern "win64" fn back() -> ! {
    // SAFETY: preenchido por `do_return`, nesta thread.
    let r: Records = STORED.with(|g| unsafe { *g.get() });
    restore(&r)
}

fn restore(r: &Records) -> ! {
    if let Some(v) = HIGH.take() {
        // SAFETY: só há `Some` quando o processador tem AVX.
        unsafe { load_high(v.as_ptr()) };
    }
    // SAFETY: contexto do convidado capturado por uma exceção, com rip e rsp ajustados.
    unsafe { RtlRestoreContext(&r.0, std::ptr::null()) }
}

fn mount_pending(ctx: &mut CONTEXT) {
    let mut restart = RESTART.take();
    // A máscara que o frame mais antigo repõe: a de antes de um sigsuspend/ppoll, se houver.
    let mut restore = super::mask_previous();
    let mut fail = FAIL.take();
    loop {
        let info = match fail.take() {
            Some(i) => i,
            None => match super::next() {
                Some(i) => i,
                None => break,
            },
        };
        let action = super::action(info.signal);
        if action[0] <= super::SIG_IGN {
            super::without_handler(info, action[0]);
            continue;
        }
        let [handler, flags, restorer, mask] = action;
        if flags & SA_RESETHAND != 0 {
            super::forget_action(info.signal);
        }
        if let Some((nr, ip)) = restart.take() {
            if flags & SA_RESTART != 0 {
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
    }
    // Nada rodou: a syscall recomeça e a máscara temporária sai.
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

/// Escreve o frame e aponta `ctx` para o handler.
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
    // SAFETY: área da pilha do convidado abaixo do rsp dele (ou a pilha alternativa).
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
    for (i, v) in info.bytes().chunks_exact(8).enumerate() {
        put(
            si + 8 * i as u64,
            u64::from_le_bytes(v.try_into().expect("8 bytes")),
        );
    }
    // SAFETY: FltSave tem os 512 bytes do formato fxsave.
    let state = unsafe {
        std::slice::from_raw_parts((&raw const ctx.Anonymous.FltSave).cast::<u8>(), FPSTATE)
    };
    let area = &mut frame[(fp - base) as usize..];
    area[..FPSTATE].copy_from_slice(state);
    if let Some(v) = high {
        // struct _fpx_sw_bytes, no fim livre do fxsave.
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
    ctx.EFlags &= !DF;
}

/// rt_sigreturn: o rsp aponta para o ucontext (o restorer já saiu pelo `ret` do handler). Com
/// AVX o resto da volta passa pela pilha do host; sem sinais novos, `ctx` é desviado para lá.
pub fn do_return(ctx: &mut CONTEXT) {
    HIGH.set(None);
    let uc = ctx.Rsp;
    // SAFETY: frame montado por `mount`, possivelmente alterado pelo handler.
    let read = |off: u64| unsafe { mem::read(uc + off, 8) };
    let r: [u64; 18] = std::array::from_fn(|i| read(40 + 8 * i as u64));
    [
        ctx.R8, ctx.R9, ctx.R10, ctx.R11, ctx.R12, ctx.R13, ctx.R14, ctx.R15, ctx.Rdi, ctx.Rsi,
        ctx.Rbp, ctx.Rbx, ctx.Rdx, ctx.Rax, ctx.Rcx, ctx.Rsp, ctx.Rip,
    ] = r[..17].try_into().expect("17 registradores");
    ctx.EFlags = (ctx.EFlags & !USER_FLAGS) | (r[17] as u32 & USER_FLAGS);
    let fp = read(224);
    if fp != 0 {
        // SAFETY: fpstate de 512 bytes; MXCSR é mascarado para não gerar #GP ao repor.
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

/// Depois de `do_return`: repõe as metades altas dos YMM, que o contexto da exceção não leva.
pub fn finish_return(ctx: &mut CONTEXT) {
    let high = HIGH.get();
    if high.is_some() {
        keep(ctx);
        (ctx.Rip, ctx.Rsp) = threads::context_host(back);
    }
}

/// No execve o programa novo começa sem pilha alternativa.
pub fn no_exec() {
    ALTERNATIVE.set((0, SS_DISABLE, 0));
    mark(false);
}

/// sigaltstack(ss, old_ss). `rsp` é o do convidado: dentro da pilha alternativa ela não muda.
pub fn sigaltstack(new: u64, old: u64, rsp: u64) -> i64 {
    let current = ALTERNATIVE.get();
    let inside = in_alternative(rsp, current);
    let request = (new != 0).then(|| {
        // SAFETY: stack_t do convidado: ss_sp, ss_flags (int), ss_size.
        unsafe {
            (
                mem::read(new, 8),
                mem::read(new + 8, 4),
                mem::read(new + 16, 8),
            )
        }
    });
    if old != 0 {
        // SAFETY: stack_t do convidado.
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
                ALTERNATIVE.set((base, 0, size));
            }
            _ => return -EINVAL,
        }
    }
    0
}
