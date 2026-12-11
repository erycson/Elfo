//! Sequência de carga: mm -> arquivos/proc -> imagem (+ interpretador) -> reescrita
//! -> proteção -> VEH -> pilha -> entry.

use crate::elf::{self, Elf, PF_R, PF_W, PF_X};
use crate::procfs;
use crate::stack::{self, AT_BASE, AT_ENTRY, AT_PAGESZ, AT_PHDR, AT_PHENT, AT_PHNUM};
use crate::{files, image, mm, rewrite, trace, veh};
use std::convert::Infallible;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const PAGE_SIZE: u64 = 4096;

/// Raiz do convidado: a variável ELFO_ROOT, se definida (ex.: uma distro inteira com /usr e /lib),
/// ou a pasta do programa.
fn raiz_do_convidado(program: &Path) -> PathBuf {
    match env::var_os("ELFO_ROOT") {
        Some(r) => PathBuf::from(r),
        None => program.parent().unwrap_or(Path::new(".")).to_path_buf(),
    }
}

/// Com ELFO_ROOT, argv[0] vira o caminho de convidado do programa (ex.: /usr/bin/python3.12).
fn argv_do_convidado(program: &Path, root: &Path, args: &[String]) -> Vec<String> {
    let mut argv = args.to_vec();
    if let (Ok(rel), Some(first)) = (program.strip_prefix(root), argv.first_mut()) {
        *first = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
    }
    argv
}
const PHENT: u64 = 56;

/// Carrega e executa `program`. `guest_args` é o argv do convidado (argv[0] incluso).
/// Só retorna em erro: em sucesso o convidado termina o processo com exit_group.
/// Se o ELF pede interpretador (PT_INTERP), o ld.so da raiz do convidado é carregado e
/// assume a entrada; ele então carrega as bibliotecas com mmap, como no Linux.
pub fn run(program: &Path, guest_args: &[String]) -> Result<Infallible, String> {
    mm::init()?;
    let root = raiz_do_convidado(program);
    let argv = argv_do_convidado(program, &root, guest_args);
    let guest_name = program
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    files::init(root.clone(), &files::tmpfs_from_env());
    let envp: Vec<String> = env::vars().map(|(k, v)| format!("{k}={v}")).collect();
    procfs::set_process(
        program.to_path_buf(),
        guest_name.clone(),
        argv.clone(),
        envp.clone(),
    );

    let data =
        fs::read(program).map_err(|e| format!("nao consegui ler {}: {e}", program.display()))?;
    let elf = elf::parse(&data)?;
    let base = image::load(&elf, &data)?;
    veh::add_sites(rewrite::rewrite(&elf, base)?);
    image::protect(&elf, base)?;
    record_image(&elf, base, &guest_name);
    let main_entry = base + elf.entry;

    let (entry, interp_base) = match &elf.interp {
        None => (main_entry, 0),
        Some(guest) => load_interp(guest)?,
    };
    veh::install();

    let (stack_base, stack_region) = stack::alloc()?;
    mm::record(
        stack_base,
        stack_region.len() as u64,
        mm::PROT_READ | mm::PROT_WRITE,
        "[stack]",
    );
    let aux = auxv(&elf, base, main_entry, interp_base);
    let sp = stack::fill(stack_region, stack_base, &argv, &envp, &aux);
    trace!("entry=0x{entry:x} sp=0x{sp:x}");
    // SAFETY: entry e sp pertencem à imagem e à pilha recém-mapeadas; o VEH já está instalado.
    unsafe { enter(entry, sp) }
}

/// Carrega o interpretador (ET_DYN) de `guest` e devolve (entrada, base).
fn load_interp(guest: &str) -> Result<(u64, u64), String> {
    let host = files::host_path(guest)?;
    let data = fs::read(&host).map_err(|e| format!("interpretador {guest}: {e}"))?;
    let elf = elf::parse(&data).map_err(|e| format!("interpretador {guest}: {e}"))?;
    if !elf.is_dyn() {
        return Err(format!("interpretador {guest} precisa ser ET_DYN"));
    }
    let base = image::load(&elf, &data)?;
    veh::add_sites(rewrite::rewrite(&elf, base)?);
    image::protect(&elf, base)?;
    record_image(&elf, base, guest);
    trace!("interpretador {guest} em 0x{base:x}");
    Ok((base + elf.entry, base))
}

/// Registra cada segmento PT_LOAD em /proc/self/maps.
fn record_image(elf: &Elf, base: u64, name: &str) {
    for s in &elf.segments {
        let start = (base + s.vaddr) & !(PAGE_SIZE - 1);
        let end = (base + s.vaddr + s.memsz + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let perms = [
            (PF_R, mm::PROT_READ),
            (PF_W, mm::PROT_WRITE),
            (PF_X, mm::PROT_EXEC),
        ]
        .iter()
        .filter(|(pf, _)| s.flags & pf != 0)
        .fold(0, |acc, (_, prot)| acc | prot);
        mm::record(start, end - start, perms, name);
    }
}

fn auxv(elf: &Elf, base: u64, main_entry: u64, interp_base: u64) -> [(u64, u64); 6] {
    [
        (AT_PHDR, base + elf.phdr_vaddr),
        (AT_PHENT, PHENT),
        (AT_PHNUM, elf.phnum),
        (AT_PAGESZ, PAGE_SIZE),
        (AT_ENTRY, main_entry),
        (AT_BASE, interp_base),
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
