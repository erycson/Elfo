//! Sequência de carga: mm -> arquivos/proc -> imagem (+ interpretador) -> reescrita
//! -> proteção -> VEH -> pilha -> entry.

use crate::compose::Manifesto;
use crate::elf::{self, Elf, PF_R, PF_W, PF_X};
use crate::exec::Programa;
use crate::imagem::Imagem;
use crate::procfs;
use crate::stack::{self, AT_BASE, AT_ENTRY, AT_PAGESZ, AT_PHDR, AT_PHENT, AT_PHNUM};
use crate::{files, fsemu, image, mm, processo, rewrite, sinais, threads, trace, veh};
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

/// Caminho do programa visto de dentro da raiz; fora dela, só o nome, na raiz.
fn caminho_no_convidado(program: &Path, root: &Path, nome: &str) -> String {
    let absoluto = |p: &Path| {
        let p = if p.as_os_str().is_empty() {
            Path::new(".")
        } else {
            p
        };
        std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
    };
    match absoluto(program).strip_prefix(absoluto(root)) {
        Ok(rel) => format!(
            "/{}",
            rel.to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/")
        ),
        Err(_) => format!("/{nome}"),
    }
}

/// Variáveis que só existem por o hospedeiro ser Windows.
const SO_DO_WINDOWS: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMW6432",
    "COMPUTERNAME",
    "COMSPEC",
    "DRIVERDATA",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "LOGONSERVER",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATHEXT",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMW6432",
    "PSMODULEPATH",
    "PUBLIC",
    "SESSIONNAME",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "USERDOMAIN",
    "USERDOMAIN_ROAMINGPROFILE",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];

/// O valor traz um caminho do Windows (`C:\...` ou `C:/...`)?
fn caminho_do_windows(v: &str) -> bool {
    let b = v.as_bytes();
    (0..b.len()).any(|i| {
        b[i].is_ascii_alphabetic()
            && (i == 0 || b[i - 1] == b';' || b[i - 1] == b'=')
            && b.get(i + 1) == Some(&b':')
            && matches!(b.get(i + 2), None | Some(0x5C | 0x2F))
    })
}

/// O ambiente de um Linux: o que o usuário definiu passa, o que é do Windows não, e o básico
/// que um login do root daria é completado.
fn ambiente_do_convidado(vars: impl Iterator<Item = (String, String)>) -> Vec<String> {
    let mut envp: Vec<String> = vars
        .filter(|(k, v)| {
            let k = k.to_ascii_uppercase();
            !k.is_empty()
                && !k.starts_with("ELFO_")
                && k != "LOADER_TRACE"
                && !k.contains('(')
                && !k.starts_with("PROCESSOR_")
                && !SO_DO_WINDOWS.contains(&k.as_str())
                && !caminho_do_windows(v)
        })
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    for (nome, valor) in [
        (
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ),
        ("HOME", "/root"),
        ("USER", "root"),
        ("LOGNAME", "root"),
        ("SHELL", "/bin/sh"),
        ("TERM", "xterm-256color"),
    ] {
        let tem = envp
            .iter()
            .any(|e| e.split_once('=').is_some_and(|(k, _)| k == nome));
        if !tem {
            envp.push(format!("{nome}={valor}"));
        }
    }
    envp
}
const PHENT: u64 = 56;

/// Carrega e executa `program`. `guest_args` é o argv do convidado (argv[0] incluso).
/// Só retorna em erro: em sucesso o convidado termina o processo com exit_group.
/// Se o ELF pede interpretador (PT_INTERP), o ld.so da raiz do convidado é carregado e
/// assume a entrada; ele então carrega as bibliotecas com mmap, como no Linux.
pub fn run(program: &Path, guest_args: &[String]) -> Result<Infallible, String> {
    mm::init()?;
    let root = raiz_do_convidado(program);
    let nome = program
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    files::init(root.clone(), &files::tmpfs_from_env());
    let envp = ambiente_do_convidado(
        env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
    );
    let caminho = caminho_no_convidado(program, &root, &nome);
    // O argv[0] é o caminho como o convidado o vê, nunca o do hospedeiro.
    let mut argv = guest_args.to_vec();
    if let Some(primeiro) = argv.first_mut() {
        primeiro.clone_from(&caminho);
    }

    let dados =
        fs::read(program).map_err(|e| format!("nao consegui ler {}: {e}", program.display()))?;
    parte_final(caminho, nome, dados, argv, envp)
}

/// Executa uma imagem (degrau 7): a camada do rootfs fica em RAM e os volumes apontam para o
/// host. `extra` substitui o `cmd` do manifesto. Só retorna em erro.
pub fn run_imagem(img: &Imagem, m: &Manifesto, extra: &[String]) -> Result<Infallible, String> {
    mm::init()?;
    files::init(PathBuf::from("."), &["/".to_string()]);
    img.monta(m)?;
    crate::portas::inicia(&m.portas, m.rede);
    crate::cred::define_usuario(&m.user)?;
    files::ops::chdir(&m.workdir).map_err(|e| format!("workdir {}: errno {}", m.workdir, -e))?;
    let envp = ambiente_do_convidado(m.env.iter().cloned());
    let mut argv = m.argv(extra);
    let caminho = acha_programa(&argv[0], &envp)?;
    let nome = caminho.rsplit('/').next().unwrap_or("").to_string();
    argv[0].clone_from(&caminho);
    let dados = files::le_tudo(files::ops::AT_FDCWD, &caminho)
        .map_err(|e| format!("nao consegui ler {caminho} (errno {})", -e))?;
    crate::saude::prepara(
        m.saude.clone(),
        &envp,
        m.reinicio != crate::saude::Reinicio::Nunca,
    );
    parte_final(caminho, nome, dados, argv, envp)
}

/// Caminho do programa dentro da imagem: o dado, se tem barra, ou o primeiro do PATH.
pub fn acha_programa(nome: &str, envp: &[String]) -> Result<String, String> {
    if nome.contains('/') {
        return Ok(nome.to_string());
    }
    let path = envp
        .iter()
        .find_map(|e| e.strip_prefix("PATH="))
        .unwrap_or("/usr/bin:/bin");
    path.split(':')
        .map(|d| format!("{}/{nome}", d.trim_end_matches('/')))
        .find(|c| files::ops::stat_guest(c).is_ok_and(|s| !s.eh_dir()))
        .ok_or_else(|| format!("{nome}: nao encontrado no PATH da imagem"))
}

fn parte_final(
    caminho: String,
    nome: String,
    dados: Vec<u8>,
    argv: Vec<String>,
    envp: Vec<String>,
) -> Result<Infallible, String> {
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
    threads::registra_principal();
    crate::arvore::inicia();
    veh::install();
    let (entry, sp) = instala(programa)?;
    crate::saude::start();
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
    let dados = files::le_tudo(files::ops::AT_FDCWD, guest)
        .map_err(|e| format!("interpretador {guest}: errno {}", -e))?;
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
    threads::guarda_rsp(rsp);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nada_do_windows_chega_ao_convidado() {
        let vars = [
            ("Path", r"C:\Windows;C:\x"),
            ("SystemRoot", r"C:\Windows"),
            ("ELFO_ROOT", "x"),
            ("ProgramFiles(x86)", "x"),
            ("OneDrive", r"C:\Users\a\OneDrive"),
            ("LANG", "pt_BR.UTF-8"),
            ("URL", "http://exemplo/a:/b"),
            ("HOME", "/home/a"),
        ];
        let envp = ambiente_do_convidado(vars.iter().map(|(k, v)| ((*k).into(), (*v).into())));
        for esperado in [
            "LANG=pt_BR.UTF-8",
            "URL=http://exemplo/a:/b",
            "HOME=/home/a",
        ] {
            assert!(envp.iter().any(|e| e == esperado), "{envp:?}");
        }
        assert!(envp.iter().any(|e| e.starts_with("PATH=/usr/local/sbin:")));
        let vazou = |e: &String| e.contains(char::from(0x5C)) || e.starts_with("Path=");
        assert!(!envp.iter().any(vazou), "{envp:?}");
        assert_eq!(envp.iter().filter(|e| e.starts_with("HOME=")).count(), 1);
    }
}
