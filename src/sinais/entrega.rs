//! Entrega como no kernel: um frame na pilha do convidado (restorer, ucontext, siginfo, estado
//! x87/SSE), o handler roda como código comum do convidado e `rt_sigreturn` repõe os
//! registradores do ucontext.
//!
//! O Windows monta o registro de exceção logo abaixo do rsp, então o frame não pode ser escrito
//! de dentro do VEH: o contexto é guardado, e a montagem acontece na pilha da thread do Windows.

use super::{Info, SA_NODEFER, SA_ONSTACK, SA_RESETHAND, SA_RESTART};
use crate::sys::errno::{EINTR, EINVAL, ENOMEM, EPERM, ERESTART};
use crate::{mem, processo, threads};
use std::cell::{Cell, UnsafeCell};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;
use windows_sys::Win32::System::Threading::TlsAlloc;

/// CONTEXT_AMD64 com controle, inteiros, segmentos e ponto flutuante.
const CONTEXT_COMPLETO: u32 = 0x0010_000F;
const SS_ONSTACK: u64 = 1;
const SS_DISABLE: u64 = 2;
const MINSIGSTKSZ: u64 = 2048;
const FRAME: u64 = 8 + 304 + 128;
const FPSTATE: usize = 512;
/// Área XSTATE do Linux: fxsave, cabeçalho de 64 bytes, metades altas dos YMM e a marca do fim.
const YMM: usize = 256;
const XSTATE: usize = FPSTATE + 64 + YMM;
const XSTATE_MARCA_INICIO: u32 = 0x4650_5853;
const XSTATE_MARCA_FIM: u32 = 0x4650_5845;
/// x87 | SSE | AVX.
const XFEATURES: u64 = 7;
const XSTATE_AVX: u32 = 2;
const CONTEXT_XSTATE: u32 = 0x0010_0040;
const ZONA_VERMELHA: u64 = 128;
/// Flags que o convidado pode mudar pelo ucontext (as demais são do processador/sistema).
const FLAGS_DO_USUARIO: u32 = 0x0004_0DD5;
const DF: u32 = 0x400;

#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Registros(pub CONTEXT);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocateXStateFeature(contexto: *const CONTEXT, feature: u32, len: *mut u32) -> *const u8;
    fn GetXStateFeaturesMask(contexto: *const CONTEXT, mascara: *mut u64) -> i32;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlRestoreContext(contexto: *const CONTEXT, registro: *const c_void) -> !;
}

thread_local! {
    static GUARDADO: UnsafeCell<Registros> = const {
        // SAFETY: CONTEXT zerada é um valor válido.
        UnsafeCell::new(unsafe { std::mem::zeroed() })
    };
    /// Syscall interrompida: (número, endereço que a executa de novo).
    static REINICIO: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
    /// Sinal de uma falha síncrona, entregue antes dos pendentes.
    static FALHA: Cell<Option<Info>> = const { Cell::new(None) };
    /// Metades altas dos YMM do convidado: na entrega, as interrompidas; no rt_sigreturn, as
    /// que voltam. `None` sem AVX.
    static ALTOS: Cell<Option<[u8; YMM]>> = const { Cell::new(None) };
    /// sigaltstack: (base, flags, tamanho).
    static ALTERNATIVA: Cell<(u64, u64, u64)> = const { Cell::new((0, SS_DISABLE, 0)) };
}

/// Deslocamento no TEB da marca "há o que entregar", testada pelo trampolim na volta.
pub fn teb_entrega() -> u32 {
    static SLOT: OnceLock<u32> = OnceLock::new();
    *SLOT.get_or_init(|| {
        // SAFETY: sem pré-condições.
        let i = unsafe { TlsAlloc() };
        assert!(i < 64, "sem slot de TLS no TEB");
        // TEB64.TlsSlots
        0x1480 + 8 * i
    })
}

pub fn marca(v: bool) {
    let off = u64::from(teb_entrega());
    // SAFETY: o slot de TLS é do loader.
    unsafe {
        std::arch::asm!("mov qword ptr gs:[{o}], {v}", o = in(reg) off, v = in(reg) u64::from(v),
            options(nostack, preserves_flags));
    }
}

/// Há algo a entregar nesta thread? Zera a marca.
pub fn toma_marca() -> bool {
    let off = u64::from(teb_entrega());
    let v: u64;
    // SAFETY: o slot de TLS é do loader.
    unsafe {
        std::arch::asm!("xor {v:e}, {v:e}", "xchg {v}, qword ptr gs:[{o}]",
            v = out(reg) v, o = in(reg) off, options(nostack));
    }
    v != 0
}

fn tem_avx() -> bool {
    std::arch::is_x86_feature_detected!("avx")
}

/// Metades altas dos YMM num contexto de exceção (zeradas se o processador as tem no estado
/// inicial).
fn altos_de(ctx: &CONTEXT) -> Option<[u8; YMM]> {
    if !tem_avx() || ctx.ContextFlags & CONTEXT_XSTATE != CONTEXT_XSTATE {
        return None;
    }
    let mut presentes = 0;
    let mut v = [0u8; YMM];
    let mut len = 0;
    // SAFETY: contexto de exceção com área XSTATE.
    unsafe {
        if GetXStateFeaturesMask(ctx, &mut presentes) == 0 {
            return None;
        }
        let p = LocateXStateFeature(ctx, XSTATE_AVX, &mut len);
        if presentes & (1 << XSTATE_AVX) != 0 && !p.is_null() && len as usize >= YMM {
            std::ptr::copy_nonoverlapping(p, v.as_mut_ptr(), YMM);
        }
    }
    Some(v)
}

/// Põe as metades altas nos registradores. Só XMM/YMM mudam, e `RtlRestoreContext` repõe os XMM
/// com instruções que preservam a metade alta.
#[target_feature(enable = "avx")]
unsafe fn carrega_altos(p: *const u8) {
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
/// `reinicio` vale quando a syscall devolveu ERESTART (em `ctx.Rax`).
pub fn desvia(ctx: &mut CONTEXT, reinicio: Option<(u64, u64)>) {
    marca(false);
    // Um passo único pendente não pode seguir para dentro do handler.
    ctx.EFlags &= !0x100;
    REINICIO.set(reinicio.filter(|_| ctx.Rax as i64 == -ERESTART));
    ALTOS.set(altos_de(ctx));
    guarda(ctx);
    (ctx.Rip, ctx.Rsp) = threads::contexto_host(despacha);
}

/// Sinal liberado pela máscara que o rt_sigreturn repôs: as metades altas a salvar no novo
/// frame são as que acabaram de sair do frame anterior.
pub fn desvia_na_volta(ctx: &mut CONTEXT) {
    let altos = ALTOS.get();
    desvia(ctx, None);
    if altos.is_some() {
        ALTOS.set(altos);
    }
}

fn guarda(ctx: &CONTEXT) {
    // SAFETY: só esta thread toca o próprio buffer, e `despacha` ainda não rodou.
    GUARDADO.with(|g| unsafe {
        (*g.get()).0 = *ctx;
        // A cópia não leva a área XSTATE que o contexto da exceção possa anunciar.
        (*g.get()).0.ContextFlags = CONTEXT_COMPLETO;
    });
}

/// Como `desvia`, para uma falha do próprio código (SIGSEGV, SIGFPE...). Sinal ignorado ou
/// bloqueado numa falha mata o processo, como no Linux.
pub fn falha(ctx: &mut CONTEXT, info: Info) {
    let acao = super::acao(info.sinal);
    if acao[0] <= super::SIG_IGN || super::mascara() & super::bit(info.sinal) != 0 {
        processo::morrer_por_sinal(info.sinal);
    }
    FALHA.set(Some(info));
    desvia(ctx, None);
}

/// Já na pilha do host: monta um frame por sinal entregável e volta ao convidado.
extern "win64" fn despacha() -> ! {
    // SAFETY: preenchido por `desvia`, nesta thread.
    let mut r: Registros = GUARDADO.with(|g| unsafe { *g.get() });
    {
        let _d = threads::entra();
        monta_pendentes(&mut r.0);
    }
    if threads::termina_agora() {
        threads::vai_para_o_host(threads::fim);
    }
    // O handler começa e o programa continua com estes registradores.
    restaura(&r)
}

/// Volta do rt_sigreturn com AVX: já na pilha do host, repõe tudo.
extern "win64" fn volta() -> ! {
    // SAFETY: preenchido por `retorna`, nesta thread.
    let r: Registros = GUARDADO.with(|g| unsafe { *g.get() });
    restaura(&r)
}

fn restaura(r: &Registros) -> ! {
    if let Some(v) = ALTOS.take() {
        // SAFETY: só há `Some` quando o processador tem AVX.
        unsafe { carrega_altos(v.as_ptr()) };
    }
    // SAFETY: contexto do convidado capturado por uma exceção, com rip e rsp ajustados.
    unsafe { RtlRestoreContext(&r.0, std::ptr::null()) }
}

fn monta_pendentes(ctx: &mut CONTEXT) {
    let mut reinicio = REINICIO.take();
    // A máscara que o frame mais antigo repõe: a de antes de um sigsuspend/ppoll, se houver.
    let mut repor = super::mascara_anterior();
    let mut falha = FALHA.take();
    loop {
        let info = match falha.take() {
            Some(i) => i,
            None => match super::proximo() {
                Some(i) => i,
                None => break,
            },
        };
        let acao = super::acao(info.sinal);
        if acao[0] <= super::SIG_IGN {
            super::sem_handler(info, acao[0]);
            continue;
        }
        let [handler, flags, restorer, mascara] = acao;
        if flags & SA_RESETHAND != 0 {
            super::esquece_acao(info.sinal);
        }
        if let Some((nr, ip)) = reinicio.take() {
            if flags & SA_RESTART != 0 {
                (ctx.Rax, ctx.Rip) = (nr, ip);
            } else {
                ctx.Rax = -EINTR as u64;
            }
        }
        let antiga = repor.take().unwrap_or_else(super::mascara);
        monta(ctx, info, handler, flags, restorer, antiga);
        let proprio = if flags & SA_NODEFER != 0 {
            0
        } else {
            super::bit(info.sinal)
        };
        super::define_mascara(super::mascara() | mascara | proprio);
    }
    // Nada rodou: a syscall recomeça e a máscara temporária sai.
    if let Some((nr, ip)) = reinicio {
        (ctx.Rax, ctx.Rip) = (nr, ip);
    }
    if let Some(m) = repor {
        super::define_mascara(m);
    }
}

fn na_alternativa(rsp: u64, (base, flags, tamanho): (u64, u64, u64)) -> bool {
    flags & SS_DISABLE == 0 && rsp > base && rsp <= base + tamanho
}

/// Escreve o frame e aponta `ctx` para o handler.
fn monta(
    ctx: &mut CONTEXT,
    info: Info,
    handler: u64,
    flags: u64,
    restorer: u64,
    mascara_antiga: u64,
) {
    let alt = ALTERNATIVA.get();
    let dentro_da_alt = na_alternativa(ctx.Rsp, alt);
    let sp = if flags & SA_ONSTACK != 0 && alt.1 & SS_DISABLE == 0 && !dentro_da_alt {
        alt.0 + alt.2
    } else {
        ctx.Rsp - ZONA_VERMELHA
    };
    let altos = ALTOS.get();
    let tam_fp = if altos.is_some() { XSTATE + 4 } else { FPSTATE };
    let fp = (sp - tam_fp as u64) & !63;
    let base = ((fp - FRAME) & !15) - 8;
    let uc = base + 8;
    let si = uc + 304;
    // SAFETY: área da pilha do convidado abaixo do rsp dele (ou a pilha alternativa).
    let quadro = unsafe { mem::slice_mut(base, (fp - base) as usize + tam_fp) };
    quadro.fill(0);
    let mut poe = |endereco: u64, v: u64| {
        let k = (endereco - base) as usize;
        quadro[k..k + 8].copy_from_slice(&v.to_le_bytes());
    };
    poe(base, restorer);
    // uc_stack
    poe(uc + 16, alt.0);
    poe(uc + 24, if dentro_da_alt { SS_ONSTACK } else { alt.1 });
    poe(uc + 32, alt.2);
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
        poe(uc + 40 + 8 * i as u64, v);
    }
    // cs, gs, fs, ss
    poe(uc + 40 + 144, 0x33 | 0x2b << 48);
    poe(uc + 40 + 168, mascara_antiga);
    if matches!(info.sinal, 7 | 11) {
        poe(uc + 40 + 176, info.valor);
    }
    poe(uc + 224, fp);
    poe(uc + 296, mascara_antiga);
    for (i, v) in info.bytes().chunks_exact(8).enumerate() {
        poe(
            si + 8 * i as u64,
            u64::from_le_bytes(v.try_into().expect("8 bytes")),
        );
    }
    // SAFETY: FltSave tem os 512 bytes do formato fxsave.
    let estado = unsafe {
        std::slice::from_raw_parts((&raw const ctx.Anonymous.FltSave).cast::<u8>(), FPSTATE)
    };
    let area = &mut quadro[(fp - base) as usize..];
    area[..FPSTATE].copy_from_slice(estado);
    if let Some(v) = altos {
        // struct _fpx_sw_bytes, no fim livre do fxsave.
        area[464..468].copy_from_slice(&XSTATE_MARCA_INICIO.to_le_bytes());
        area[468..472].copy_from_slice(&(XSTATE as u32 + 4).to_le_bytes());
        area[472..480].copy_from_slice(&XFEATURES.to_le_bytes());
        area[480..484].copy_from_slice(&(XSTATE as u32).to_le_bytes());
        area[FPSTATE..FPSTATE + 8].copy_from_slice(&XFEATURES.to_le_bytes());
        area[FPSTATE + 64..XSTATE].copy_from_slice(&v);
        area[XSTATE..XSTATE + 4].copy_from_slice(&XSTATE_MARCA_FIM.to_le_bytes());
        // uc_flags = UC_FP_XSTATE
        quadro[(uc - base) as usize] = 1;
    }

    ctx.Rip = handler;
    ctx.Rsp = base;
    ctx.Rdi = u64::from(info.sinal);
    ctx.Rsi = si;
    ctx.Rdx = uc;
    ctx.Rax = 0;
    ctx.EFlags &= !DF;
}

/// rt_sigreturn: o rsp aponta para o ucontext (o restorer já saiu pelo `ret` do handler). Com
/// AVX o resto da volta passa pela pilha do host; sem sinais novos, `ctx` é desviado para lá.
pub fn retorna(ctx: &mut CONTEXT) {
    ALTOS.set(None);
    let uc = ctx.Rsp;
    // SAFETY: frame montado por `monta`, possivelmente alterado pelo handler.
    let le = |off: u64| unsafe { mem::read(uc + off, 8) };
    let r: [u64; 18] = std::array::from_fn(|i| le(40 + 8 * i as u64));
    [
        ctx.R8, ctx.R9, ctx.R10, ctx.R11, ctx.R12, ctx.R13, ctx.R14, ctx.R15, ctx.Rdi, ctx.Rsi,
        ctx.Rbp, ctx.Rbx, ctx.Rdx, ctx.Rax, ctx.Rcx, ctx.Rsp, ctx.Rip,
    ] = r[..17].try_into().expect("17 registradores");
    ctx.EFlags = (ctx.EFlags & !FLAGS_DO_USUARIO) | (r[17] as u32 & FLAGS_DO_USUARIO);
    let fp = le(224);
    if fp != 0 {
        // SAFETY: fpstate de 512 bytes; MXCSR é mascarado para não gerar #GP ao repor.
        unsafe {
            let destino = (&raw mut ctx.Anonymous.FltSave).cast::<u8>();
            std::ptr::copy_nonoverlapping(fp as *const u8, destino, FPSTATE);
            ctx.Anonymous.FltSave.MxCsr &= 0xFFFF;
            ctx.MxCsr = ctx.Anonymous.FltSave.MxCsr;
            let marca = std::ptr::read_unaligned((fp + 464) as *const u32);
            if marca == XSTATE_MARCA_INICIO && tem_avx() {
                let mut v = [0u8; YMM];
                std::ptr::copy_nonoverlapping(
                    (fp as usize + FPSTATE + 64) as *const u8,
                    v.as_mut_ptr(),
                    YMM,
                );
                ALTOS.set(Some(v));
            }
        }
    }
    super::define_mascara(le(296));
}

/// Depois de `retorna`: repõe as metades altas dos YMM, que o contexto da exceção não leva.
pub fn conclui_retorno(ctx: &mut CONTEXT) {
    let altos = ALTOS.get();
    if altos.is_some() {
        guarda(ctx);
        (ctx.Rip, ctx.Rsp) = threads::contexto_host(volta);
    }
}

/// No execve o programa novo começa sem pilha alternativa.
pub fn no_exec() {
    ALTERNATIVA.set((0, SS_DISABLE, 0));
    marca(false);
}

/// sigaltstack(ss, old_ss). `rsp` é o do convidado: dentro da pilha alternativa ela não muda.
pub fn sigaltstack(novo: u64, antigo: u64, rsp: u64) -> i64 {
    let atual = ALTERNATIVA.get();
    let dentro = na_alternativa(rsp, atual);
    let pedido = (novo != 0).then(|| {
        // SAFETY: stack_t do convidado: ss_sp, ss_flags (int), ss_size.
        unsafe {
            (
                mem::read(novo, 8),
                mem::read(novo + 8, 4),
                mem::read(novo + 16, 8),
            )
        }
    });
    if antigo != 0 {
        // SAFETY: stack_t do convidado.
        unsafe {
            mem::write(antigo, 8, atual.0);
            mem::write(antigo + 8, 8, if dentro { SS_ONSTACK } else { atual.1 });
            mem::write(antigo + 16, 8, atual.2);
        }
    }
    if let Some((base, flags, tamanho)) = pedido {
        if dentro {
            return -EPERM;
        }
        const SS_AUTODISARM: u64 = 1 << 31;
        match flags & !SS_AUTODISARM {
            SS_DISABLE => ALTERNATIVA.set((0, SS_DISABLE, 0)),
            0 | SS_ONSTACK => {
                if tamanho < MINSIGSTKSZ {
                    return -ENOMEM;
                }
                ALTERNATIVA.set((base, 0, tamanho));
            }
            _ => return -EINVAL,
        }
    }
    0
}
