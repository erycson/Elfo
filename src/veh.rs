//! Vectored Exception Handler: captura os int3 plantados por `rewrite` e
//! executa a syscall ou o acesso fs: correspondente, depois retoma a execução.
//! No x64 o Windows reporta `Rip` apontando para o próprio int3.

use crate::sites::Sites;
use crate::{fsemu, processo, sys, threads, trace};
use iced_x86::{Code, Instruction};
use std::sync::{Once, RwLock};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS,
};

const EXCEPTION_BREAKPOINT: u32 = 0x8000_0003;
const EXCEPTION_ACCESS_VIOLATION: u32 = 0xC000_0005;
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
    if code == EXCEPTION_ACCESS_VIOLATION {
        // SAFETY: numa violação de acesso o segundo parâmetro é o endereço.
        let addr = unsafe { (*(*info).ExceptionRecord).ExceptionInformation[1] } as u64;
        let _d = threads::entra();
        return if crate::mm::falta(addr) {
            CONTINUE_EXECUTION
        } else {
            CONTINUE_SEARCH
        };
    }
    if code != EXCEPTION_BREAKPOINT {
        return CONTINUE_SEARCH;
    }
    let found = {
        let _d = threads::entra();
        SITES.read().ok().and_then(|s| s.get(ctx.Rip).copied())
    };
    let Some(site) = found else {
        return CONTINUE_SEARCH;
    };
    {
        let _d = threads::entra();
        crate::trace!(
            "veh trap 0x{:x} {}",
            site.ip(),
            if site.code() == iced_x86::Code::Syscall {
                "sys"
            } else {
                "fs"
            }
        );
    }
    if let Err(e) = trap(ctx, &site) {
        eprintln!("[loader] {e} (em 0x{:x})", site.ip());
        std::process::exit(134);
    }
    CONTINUE_EXECUTION
}

/// Executa o efeito de um ponto reescrito e posiciona Rip logo após a instrução original.
fn trap(ctx: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    if ins.code() == Code::Syscall {
        let nr = ctx.Rax;
        let ret = match sys::clone_de_thread(ctx, ins.ip() + 2) {
            Some(r) => r,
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
        Ok(())
    } else {
        let _d = threads::entra();
        fsemu::emulate(ctx, ins)?;
        ctx.Rip = ins.ip() + ins.len() as u64;
        Ok(())
    }
}
