//! Vectored Exception Handler: captura os int3 plantados por `rewrite` e
//! executa a syscall ou o acesso fs: correspondente, depois retoma a execução.
//! No x64 o Windows reporta `Rip` apontando para o próprio int3.

use crate::signals::{self, Info, delivery};
use crate::sites::Sites;
use crate::{fsemu, process, sys, threads, trace};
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
pub fn clear_sites() {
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
        let (kind, addr) = unsafe {
            let e = &(*(*info).ExceptionRecord).ExceptionInformation;
            (e[0], e[1] as u64)
        };
        {
            let _d = threads::enter();
            if let Some(step) = crate::mm::missing_rwx(addr, kind, ctx.Rip) {
                // Escrita na própria página que executa: uma instrução com tudo liberado.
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
            // 1 = nada mapeado, 2 = sem permissão.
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
            // Já em código do loader (um trampolim chamou): a volta confere a marca.
            delivery::mark(true);
        } else if crate::rewrite::em_stub(ctx.Rip) {
            // No meio de um trampolim: anda mais uma instrução.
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
        // Outra thread pode ter desfeito ou refeito o ponto entre o int3 e a busca.
        let _d = threads::enter();
        let has = || SITES.read().is_ok_and(|s| s.get(rip).is_some());
        if crate::mm::point_changed(rip, has) {
            return CONTINUE_EXECUTION;
        }
    }
    let Some(site) = found else {
        // int3 do próprio programa: o Linux informa o rip depois dele.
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
                Code::Jmp_rel32_64 => "sinal",
                _ => "fs",
            }
        );
    }
    // Passo único ainda pendente num syscall: a flag não pode passar para o filho de um fork nem
    // para a emulação. O sinal fica para a volta.
    if site.code() == Code::Syscall && ctx.EFlags & 0x100 != 0 && threads::take_interruption() {
        ctx.EFlags &= !0x100;
        delivery::mark(true);
    }
    if let Err(e) = trap(ctx, &site) {
        eprintln!("[loader] {e} (em 0x{:x})", site.ip());
        std::process::exit(134);
    }
    CONTINUE_EXECUTION
}

/// Falha do próprio código do convidado: vira sinal. Falha do loader ou do Windows segue adiante.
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

/// Executa o efeito de um ponto reescrito e posiciona Rip logo após a instrução original.
fn trap(ctx: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    if ins.code() == Code::Jmp_rel32_64 {
        // O ponto de entrega depois de um trampolim; o destino é onde a syscall recomeça.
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
            // A máscara reposta pode liberar mais sinais.
            if signals::delivery() {
                // `divert` lê os registradores do próprio contexto.
                delivery::divert_in_back(ctx);
            } else {
                delivery::finish_return(ctx);
            }
            return Ok(());
        }
        let ret = match sys::thread_clone(ctx, ins.ip() + 2) {
            Some(r) => r,
            // Precisa do rsp do convidado, que só o contexto tem.
            None if nr == SYS_SIGALTSTACK => delivery::sigaltstack(ctx.Rdi, ctx.Rsi, ctx.Rsp),
            None => sys::dispatch(ctx),
        };
        if let Some(destination) = sys::detour(nr, ret) {
            // O handler volta num contexto do loader, fora da pilha do convidado.
            (ctx.Rip, ctx.Rsp) = threads::context_host(destination);
            return Ok(());
        }
        let stack = process::take_stack_new();
        if stack != 0 {
            ctx.Rsp = stack;
        }
        // Convenção do `syscall`: rcx recebe o rip de retorno e r11 as flags.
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
