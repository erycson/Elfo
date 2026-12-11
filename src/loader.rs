//! Sequência de carga: mm -> arquivos/proc -> imagem (+ interpretador) -> reescrita
//! -> proteção -> VEH -> pilha -> entry.

use crate::elf::{self, Elf, PF_R, PF_W, PF_X};
use crate::exec::{self, Programa};
use crate::procfs;
use crate::stack::{self, AT_BASE, AT_ENTRY, AT_PAGESZ, AT_PHDR, AT_PHENT, AT_PHNUM};
use crate::{files, fsemu, image, mm, processo, rewrite, sinais, trace, veh};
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
    let nome = program
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    files::init(root.clone(), &files::tmpfs_from_env());
    let envp: Vec<String> = env::vars().map(|(k, v)| format!("{k}={v}")).collect();
    let caminho = match program.strip_prefix(&root) {
        Ok(rel) => format!("/{}", rel.to_string_lossy().replace('\\', "/")),
        Err(_) => format!("/{nome}"),
    };

    let dados =
        fs::read(program).map_err(|e| format!("nao consegui ler {}: {e}", program.display()))?;
    let elf = elf::parse(&dados)?;
    let interp = match &elf.interp {
        None => None,
        Some(guest) => Some(le_interpretador(guest)?),
    };
    let programa = Programa {
        caminho,
        nome,
        dados,
        elf,
        interp,
        argv,
        envp,
    };
    veh::install();
    let (entry, sp) = instala(programa)?;
    // SAFETY: entry e sp pertencem à imagem e à pilha recém-mapeadas; o VEH já está instalado.
    unsafe { enter(entry, sp) }
}

/// execve: descarta o programa atual e salta para `p`. Já não há para onde voltar em erro.
pub fn substituir(p: Programa) -> ! {
    mm::flush_shared();
    files::fecha_no_exec();
    veh::limpa_sites();
    image::libera();
    stack::libera();
    fsemu::set_base(0);
    sinais::no_exec();
    match mm::reset().and_then(|()| instala(p)) {
        // SAFETY: como em `run`.
        Ok((entry, sp)) => unsafe { enter(entry, sp) },
        Err(e) => {
            eprintln!("[loader] execve: {e}");
            processo::morrer_por_sinal(11)
        }
    }
}

fn le_interpretador(guest: &str) -> Result<(String, Vec<u8>, Elf), String> {
    let host = files::host_path(guest)?;
    let dados = fs::read(&host).map_err(|e| format!("interpretador {guest}: {e}"))?;
    let elf = elf::parse(&dados).map_err(|e| format!("interpretador {guest}: {e}"))?;
    if !elf.is_dyn() {
        return Err(format!("interpretador {guest} precisa ser ET_DYN"));
    }
    Ok((guest.to_string(), dados, elf))
}

/// Mapeia a imagem (e o interpretador), monta a pilha e devolve (entrada, rsp).
fn instala(p: Programa) -> Result<(u64, u64), String> {
    let elf = &p.elf;
    let base = image::load(elf, &p.dados)?;
    veh::add_sites(rewrite::rewrite(elf, base)?);
    image::protect(elf, base)?;
    record_image(elf, base, &p.nome);
    let main_entry = base + elf.entry;

    let (entry, interp_base) = match &p.interp {
        None => (main_entry, 0),
        Some((guest, dados, elf)) => {
            let base = image::load(elf, dados)?;
            veh::add_sites(rewrite::rewrite(elf, base)?);
            image::protect(elf, base)?;
            record_image(elf, base, guest);
            trace!("interpretador {guest} em 0x{base:x}");
            (base + elf.entry, base)
        }
    };

    let (stack_base, stack_region) = stack::alloc()?;
    mm::record(
        stack_base,
        stack_region.len() as u64,
        mm::PROT_READ | mm::PROT_WRITE,
        "[stack]",
    );
    let aux = auxv(elf, base, main_entry, interp_base);
    let sp = stack::fill(stack_region, stack_base, &p.argv, &p.envp, &aux);
    procfs::set_process(p.dados, p.caminho, p.nome, p.argv, p.envp);
    trace!("entry=0x{entry:x} sp=0x{sp:x}");
    Ok((entry, sp))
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
    let rsp: u64;
    // SAFETY: só lê o rsp.
    unsafe { std::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack)) };
    exec::guarda_rsp(rsp);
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
