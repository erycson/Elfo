//! Sequência de carga: ELF -> imagem -> reescrita -> proteção -> VEH -> pilha -> entry.

use crate::elf::{self, Elf};
use crate::stack::{self, AT_ENTRY, AT_PAGESZ, AT_PHDR, AT_PHENT, AT_PHNUM};
use crate::{files, image, mm, rewrite, trace, veh};
use std::convert::Infallible;
use std::env;
use std::fs;
use std::path::Path;

const PAGE_SIZE: u64 = 4096;
const PHENT: u64 = 56;

/// Carrega e executa `program`. `guest_args` é o argv do convidado (argv[0] incluso).
/// Só retorna em erro: em sucesso o convidado termina o processo com exit_group.
pub fn run(program: &Path, guest_args: &[String]) -> Result<Infallible, String> {
    let data =
        fs::read(program).map_err(|e| format!("nao consegui ler {}: {e}", program.display()))?;
    let elf = elf::parse(&data)?;
    image::load(&elf, &data)?;
    let sites = rewrite::rewrite(&elf)?;
    image::protect(&elf)?;
    mm::init(elf.image_end())?;
    files::init(program.parent().unwrap_or(Path::new(".")).to_path_buf());
    veh::install(sites);

    let (stack_base, stack_region) = stack::alloc()?;
    let envp: Vec<String> = env::vars().map(|(k, v)| format!("{k}={v}")).collect();
    let aux = auxv(&elf);
    let sp = stack::fill(stack_region, stack_base, guest_args, &envp, &aux);
    trace!("entry=0x{:x} sp=0x{sp:x}", elf.entry);
    // SAFETY: entry e sp pertencem à imagem e à pilha recém-mapeadas; o VEH já está instalado.
    unsafe { enter(elf.entry, sp) }
}

fn auxv(elf: &Elf) -> [(u64, u64); 5] {
    [
        (AT_PHDR, elf.phdr_vaddr),
        (AT_PHENT, PHENT),
        (AT_PHNUM, elf.phnum),
        (AT_PAGESZ, PAGE_SIZE),
        (AT_ENTRY, elf.entry),
    ]
}

/// Salta para `entry` com rsp = `sp`, zerando rbp e rdx como o kernel faz para o _start.
///
/// # Safety
/// `entry` deve ser código executável da imagem e `sp` deve apontar para uma pilha válida
/// montada por `stack::fill`.
unsafe fn enter(entry: u64, sp: u64) -> ! {
    // SAFETY: o trecho de assembly não retorna; os registradores de entrada são explícitos.
    unsafe {
        std::arch::asm!(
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
