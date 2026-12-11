//! loader: executa um ELF x86-64 estático do Linux dentro do Windows (modo usuário).
//! Degrau 1: syscall -> int3 + VEH; write, exit_group e o mínimo do musl.

mod elf;
mod image;
mod rewrite;
mod stack;
mod veh;

use std::arch::asm;
use std::env;
use std::process::exit;
use std::sync::atomic::Ordering;

fn fail(msg: String) -> ! {
    eprintln!("[loader] {msg}");
    exit(1)
}

/// Salta para o entry do ELF com rsp já apontando para argc.
unsafe fn enter(entry: u64, sp: u64) -> ! {
    unsafe {
        asm!(
            "mov rsp, rcx",
            "xor ebp, ebp",
            "xor edx, edx",
            "jmp rax",
            in("rax") entry,
            in("rcx") sp,
            options(noreturn)
        )
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!("uso: loader <programa-elf-estatico> [argumentos...]");
        exit(2);
    }
    if env::var_os("LOADER_TRACE").is_some() {
        veh::TRACE.store(true, Ordering::Relaxed);
    }
    let path = &args[1];
    let data = std::fs::read(path).unwrap_or_else(|e| fail(format!("nao consegui ler {path}: {e}")));
    let elf = elf::parse(&data).unwrap_or_else(|e| fail(e));
    image::load(&elf, &data).unwrap_or_else(|e| fail(e));
    let sites = rewrite::rewrite(&elf).unwrap_or_else(|e| fail(e));
    image::protect(&elf).unwrap_or_else(|e| fail(e));
    veh::install(sites);

    let (sbase, ssize) = (stack::alloc().unwrap_or_else(|e| fail(e)), stack::STACK_SIZE);
    let envp: Vec<String> = env::vars().map(|(k, v)| format!("{k}={v}")).collect();
    let aux = [
        (stack::AT_PHDR, elf.phdr_vaddr),
        (stack::AT_PHENT, 56),
        (stack::AT_PHNUM, elf.phnum),
        (stack::AT_PAGESZ, 4096),
        (stack::AT_ENTRY, elf.entry),
    ];
    let sp = stack::build(sbase, ssize, &args[1..], &envp, &aux);
    unsafe { enter(elf.entry, sp) }
}
