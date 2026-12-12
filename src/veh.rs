//! Vectored Exception Handler: captura os int3 plantados por `rewrite` e
//! executa a syscall ou o acesso fs: correspondente, depois retoma a execução.
//! No x64 o Windows reporta `Rip` apontando para o próprio int3.

use crate::sinais::{self, Info, entrega};
use crate::sites::Sites;
use crate::{fsemu, processo, sys, threads, trace};
use iced_x86::{Code, Instruction};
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
const EXCEPTION_FLT_PRIMEIRA: u32 = 0xC000_008D;
const EXCEPTION_FLT_ULTIMA: u32 = 0xC000_0093;
const EXCEPTION_INT_DIVIDE_BY_ZERO: u32 = 0xC000_0094;
const EXCEPTION_INT_OVERFLOW: u32 = 0xC000_0095;
const EXCEPTION_PRIV_INSTRUCTION: u32 = 0xC000_0096;
const SSE_MULTIPLA: u32 = 0xC000_02B5;
const SSE_MULTIPLA_2: u32 = 0xC000_02B4;
const SYS_RT_SIGRETURN: u64 = 15;
const SI_KERNEL: i32 = 128;
const CONTINUE_SEARCH: i32 = 0;
const CONTINUE_EXECUTION: i32 = -1;

static SITES: RwLock<Sites> = RwLock::new(Sites::new());
static INSTALL: Once = Once::new();

/// Acrescenta pontos reescritos (imagem ou região executável mapeada depois).
pub fn add_sites(list: Vec<Instruction>) {
    trace!("{} pontos reescritos", list.len());
    SITES
        .write()
        .expect("tabela de sites envenenada")
        .extend(list);
}

/// Os bytes originais voltaram: o ponto deixa de existir.
pub fn remove_site(ip: u64) {
    SITES
        .write()
        .expect("tabela de sites envenenada")
        .remove(ip);
}

/// execve: os pontos da imagem antiga deixam de existir.
pub fn limpa_sites() {
    SITES.write().expect("tabela de sites envenenada").clear();
}

/// Instala o handler (uma vez, antes de saltar para o convidado).
pub fn install() {
    INSTALL.call_once(|| {
        // SAFETY: o handler tem a assinatura exigida e vive durante todo o processo.
        unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
    });
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: o Windows passa ponteiros válidos durante a chamada do handler.
    let (code, ctx) = unsafe {
        (
            (*(*info).ExceptionRecord).ExceptionCode as u32,
            &mut *(*info).ContextRecord,
        )
    };
    if code == EXCEPTION_ACCESS_VIOLATION || code == EXCEPTION_IN_PAGE_ERROR {
        // SAFETY: nas falhas de acesso os parâmetros são o tipo e o endereço.
        let (tipo, addr) = unsafe {
            let e = &(*(*info).ExceptionRecord).ExceptionInformation;
            (e[0], e[1] as u64)
        };
        {
            let _d = threads::entra();
            if let Some(passo) = crate::mm::falta_rwx(addr, tipo, ctx.Rip) {
                // Escrita na própria página que executa: uma instrução com tudo liberado.
                if passo {
                    ctx.EFlags |= 0x100;
                }
                return CONTINUE_EXECUTION;
            }
            if crate::mm::falta(addr) {
                return CONTINUE_EXECUTION;
            }
        }
        let alem = {
            let _d = threads::entra();
            crate::mm::alem_do_fim(addr)
        };
        let (sinal, codigo) = if code == EXCEPTION_IN_PAGE_ERROR || alem {
            (sinais::SIGBUS, 2)
        } else {
            // 1 = nada mapeado, 2 = sem permissão.
            (
                sinais::SIGSEGV,
                if crate::mm::mapeado(addr) { 2 } else { 1 },
            )
        };
        return falha(ctx, sinal, codigo, addr);
    }
    if code == EXCEPTION_SINGLE_STEP && crate::mm::passo_rwx() && !threads::interrompido() {
        ctx.EFlags &= !0x100;
        return CONTINUE_EXECUTION;
    }
    if code == EXCEPTION_SINGLE_STEP && threads::toma_interrupcao() {
        ctx.EFlags &= !0x100;
        if threads::em_modulo(ctx.Rip) {
            // Já em código do loader (um trampolim chamou): a volta confere a marca.
            entrega::marca(true);
        } else if crate::rewrite::em_stub(ctx.Rip) {
            // No meio de um trampolim: anda mais uma instrução.
            ctx.EFlags |= 0x100;
            threads::interrompe_de_novo();
        } else {
            let _d = threads::entra();
            entrega::desvia(ctx, None);
        }
        return CONTINUE_EXECUTION;
    }
    let rip = ctx.Rip;
    match code {
        EXCEPTION_BREAKPOINT => {}
        EXCEPTION_SINGLE_STEP => {
            ctx.EFlags &= !0x100;
            return falha(ctx, sinais::SIGTRAP, 2, rip);
        }
        EXCEPTION_ILLEGAL_INSTRUCTION => return falha(ctx, sinais::SIGILL, 2, rip),
        EXCEPTION_INT_DIVIDE_BY_ZERO | EXCEPTION_INT_OVERFLOW => {
            return falha(ctx, sinais::SIGFPE, 1, rip);
        }
        EXCEPTION_FLT_PRIMEIRA..=EXCEPTION_FLT_ULTIMA | SSE_MULTIPLA | SSE_MULTIPLA_2 => {
            return falha(ctx, sinais::SIGFPE, 3, rip);
        }
        EXCEPTION_PRIV_INSTRUCTION => return falha(ctx, sinais::SIGSEGV, SI_KERNEL, 0),
        EXCEPTION_DATATYPE_MISALIGNMENT => return falha(ctx, sinais::SIGBUS, 1, 0),
        _ => return CONTINUE_SEARCH,
    }
    let found = {
        let _d = threads::entra();
        SITES.read().ok().and_then(|s| s.get(ctx.Rip).copied())
    };
    if found.is_none() {
        // Outra thread pode ter desfeito ou refeito o ponto entre o int3 e a busca.
        let _d = threads::entra();
        let tem = || SITES.read().is_ok_and(|s| s.get(rip).is_some());
        if crate::mm::ponto_mudou(rip, tem) {
            return CONTINUE_EXECUTION;
        }
    }
    let Some(site) = found else {
        // int3 do próprio programa: o Linux informa o rip depois dele.
        if threads::em_modulo(rip) {
            return CONTINUE_SEARCH;
        }
        ctx.Rip += 1;
        return falha(ctx, sinais::SIGTRAP, SI_KERNEL, 0);
    };
    {
        let _d = threads::entra();
        crate::trace!(
            "veh trap 0x{:x} {}",
            site.ip(),
            match site.code() {
                Code::Syscall => "sys",
                Code::Jmp_rel32_64 => "sinal",
                _ => "fs",
            }
        );
    }
    // Passo único ainda pendente num syscall: a flag não pode passar para o filho de um fork nem
    // para a emulação. O sinal fica para a volta.
    if site.code() == Code::Syscall && ctx.EFlags & 0x100 != 0 && threads::toma_interrupcao() {
        ctx.EFlags &= !0x100;
        entrega::marca(true);
    }
    if let Err(e) = trap(ctx, &site) {
        eprintln!("[loader] {e} (em 0x{:x})", site.ip());
        std::process::exit(134);
    }
    CONTINUE_EXECUTION
}

/// Falha do próprio código do convidado: vira sinal. Falha do loader ou do Windows segue adiante.
fn falha(ctx: &mut CONTEXT, sinal: u32, codigo: i32, endereco: u64) -> i32 {
    if threads::em_modulo(ctx.Rip) {
        return CONTINUE_SEARCH;
    }
    let _d = threads::entra();
    let mut info = Info::novo(sinal, codigo, 0);
    info.valor = endereco;
    entrega::falha(ctx, info);
    CONTINUE_EXECUTION
}

/// Executa o efeito de um ponto reescrito e posiciona Rip logo após a instrução original.
fn trap(ctx: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    if ins.code() == Code::Jmp_rel32_64 {
        // O ponto de entrega depois de um trampolim; o destino é onde a syscall recomeça.
        let reinicio = (sinais::nr_interrompido(), ins.near_branch64());
        ctx.Rip += 1;
        if entrega::toma_marca() {
            let _d = threads::entra();
            entrega::desvia(ctx, Some(reinicio));
        }
        return Ok(());
    }
    if ins.code() == Code::Syscall {
        const SYS_SIGALTSTACK: u64 = 131;
        let nr = ctx.Rax;
        if nr == SYS_RT_SIGRETURN {
            let _d = threads::entra();
            entrega::retorna(ctx);
            // A máscara reposta pode liberar mais sinais.
            if sinais::entrega() {
                // `desvia` lê os registradores do próprio contexto.
                entrega::desvia_na_volta(ctx);
            } else {
                entrega::conclui_retorno(ctx);
            }
            return Ok(());
        }
        let ret = match sys::clone_de_thread(ctx, ins.ip() + 2) {
            Some(r) => r,
            // Precisa do rsp do convidado, que só o contexto tem.
            None if nr == SYS_SIGALTSTACK => entrega::sigaltstack(ctx.Rdi, ctx.Rsi, ctx.Rsp),
            None => sys::dispatch(ctx),
        };
        if let Some(destino) = sys::desvio(nr, ret) {
            // O handler volta num contexto do loader, fora da pilha do convidado.
            (ctx.Rip, ctx.Rsp) = threads::contexto_host(destino);
            return Ok(());
        }
        let pilha = processo::toma_pilha_nova();
        if pilha != 0 {
            ctx.Rsp = pilha;
        }
        // Convenção do `syscall`: rcx recebe o rip de retorno e r11 as flags.
        ctx.Rcx = ins.ip() + 2;
        ctx.R11 = u64::from(ctx.EFlags);
        ctx.Rax = ret as u64;
        ctx.Rip = ins.ip() + 2;
        if entrega::toma_marca() {
            let _d = threads::entra();
            entrega::desvia(ctx, Some((nr, ins.ip())));
        }
        Ok(())
    } else {
        let _d = threads::entra();
        fsemu::emulate(ctx, ins)?;
        ctx.Rip = ins.ip() + ins.len() as u64;
        Ok(())
    }
}
