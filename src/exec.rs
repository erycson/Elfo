//! execve no mesmo processo do Windows: o pid, os descritores e o diretório continuam; a imagem,
//! o heap, os mapeamentos e a pilha são trocados.
//!
//! Tudo que pode falhar é feito antes, com o programa antigo intacto. A troca roda fora da pilha
//! do convidado (que vai ser descartada), na pilha original do loader.

use crate::elf::{self, Elf};
use crate::files::{self, S_IFMT, S_IFREG, ops, ops::AT_FDCWD};
use crate::sys::errno::{E2BIG, EACCES, EFAULT, EINVAL, ELOOP, ENOENT, ENOEXEC};
use crate::{loader, mem, processo};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const AT_EMPTY_PATH: u64 = 0x1000;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const MAX_ARGUMENTOS: usize = 2 << 20;
const MAX_SHEBANGS: usize = 4;
const MAX_TEXTO: usize = 128 << 10;
const LINHA_SHEBANG: usize = 256;

/// Programa lido e conferido, pronto para substituir o atual.
pub struct Programa {
    /// Caminho do convidado, para /proc/self/exe.
    pub caminho: String,
    /// Nome do processo (comm).
    pub nome: String,
    pub dados: Vec<u8>,
    pub elf: Elf,
    /// Interpretador do PT_INTERP: (caminho, bytes, ELF).
    pub interp: Option<(String, Vec<u8>, Elf)>,
    pub argv: Vec<String>,
    pub envp: Vec<String>,
}

static PENDENTE: Mutex<Option<Box<Programa>>> = Mutex::new(None);
/// rsp do loader antes de saltar para o convidado: dali para baixo a pilha está livre.
static RSP_DO_LOADER: AtomicU64 = AtomicU64::new(0);

pub fn guarda_rsp(rsp: u64) {
    let _ = RSP_DO_LOADER.compare_exchange(0, rsp, Ordering::Relaxed, Ordering::Relaxed);
}

/// Lê o ELF de `caminho` (do convidado) e o interpretador dele.
fn interpretador(guest: &str) -> Result<(String, Vec<u8>, Elf), i64> {
    let dados = le_programa(AT_FDCWD, guest, true)?;
    let elf = elf::parse(&dados).map_err(|_| -ENOEXEC)?;
    if !elf.is_dyn() {
        return Err(-ENOEXEC);
    }
    Ok((guest.to_string(), dados, elf))
}

/// Bytes de um arquivo executável do convidado (disco, temp FS ou /proc).
fn le_programa(dirfd: u64, caminho: &str, segue: bool) -> Result<Vec<u8>, i64> {
    let st = ops::stat_at(dirfd, caminho, segue)?;
    if st.mode & S_IFMT != S_IFREG || st.mode & 0o111 == 0 {
        return Err(-EACCES);
    }
    files::le_tudo(dirfd, caminho)
}

/// `#!interpretador argumento`: o resto da linha é um argumento só, como no Linux.
fn shebang(dados: &[u8]) -> Option<(String, Option<String>)> {
    let linha = dados.strip_prefix(b"#!")?;
    let linha = &linha[..linha.len().min(LINHA_SHEBANG)];
    let linha = linha.split(|&b| b == b'\n').next()?;
    let linha = String::from_utf8_lossy(linha);
    let linha = linha.trim_matches([' ', '\t', '\r']);
    let (interp, resto) = linha.split_once([' ', '\t']).unwrap_or((linha, ""));
    let resto = resto.trim_matches([' ', '\t']);
    Some((
        interp.to_string(),
        (!resto.is_empty()).then(|| resto.to_string()),
    ))
}

fn prepara(
    dirfd: u64,
    caminho: String,
    mut argv: Vec<String>,
    envp: Vec<String>,
    segue: bool,
) -> Result<Programa, i64> {
    let mut atual = caminho;
    let mut dirfd = dirfd;
    for _ in 0..=MAX_SHEBANGS {
        let dados = le_programa(dirfd, &atual, segue)?;
        if let Some((interp, arg)) = shebang(&dados) {
            if interp.is_empty() {
                return Err(-ENOEXEC);
            }
            let mut novo = vec![interp.clone()];
            novo.extend(arg);
            novo.push(atual.clone());
            novo.extend(argv.into_iter().skip(1));
            argv = novo;
            atual = interp;
            dirfd = AT_FDCWD;
            continue;
        }
        let elf = elf::parse(&dados).map_err(|_| -ENOEXEC)?;
        let interp = match &elf.interp {
            Some(g) => Some(interpretador(g)?),
            None => None,
        };
        let nome = atual.rsplit('/').next().unwrap_or_default().to_string();
        // /proc/self/exe aponta para o executável de verdade, não para o próprio link.
        let caminho = ops::absoluto_com_links(dirfd, &atual, true)?;
        return Ok(Programa {
            caminho,
            nome,
            dados,
            elf,
            interp,
            argv,
            envp,
        });
    }
    Err(-ELOOP)
}

/// Vetor de strings terminado em NULL. Ponteiro nulo vale vetor vazio, como no Linux.
fn vetor(mut p: u64, total: &mut usize) -> Result<Vec<String>, i64> {
    let mut v = Vec::new();
    if p == 0 {
        return Ok(v);
    }
    loop {
        // SAFETY: vetor de ponteiros do convidado, terminado em NULL.
        let s = unsafe { mem::read(p, 8) };
        if s == 0 {
            return Ok(v);
        }
        // SAFETY: string C do convidado.
        let s = unsafe { mem::cstr(s, MAX_TEXTO) };
        *total += s.len() + 9;
        if *total > MAX_ARGUMENTOS {
            return Err(-E2BIG);
        }
        v.push(s);
        p += 8;
    }
}

/// execve / execveat. Em sucesso devolve 0 e deixa a troca pendente.
pub fn execve(dirfd: u64, caminho: u64, argv: u64, envp: u64, flags: u64) -> i64 {
    if flags & !(AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW) != 0 {
        return -EINVAL;
    }
    if caminho == 0 {
        return -EFAULT;
    }
    // SAFETY: string C do convidado.
    let mut caminho = unsafe { mem::cstr(caminho, MAX_TEXTO) };
    if caminho.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return -ENOENT;
        }
        caminho = format!("/proc/self/fd/{dirfd}");
    }
    let mut total = 0;
    let r = vetor(argv, &mut total).and_then(|mut a| {
        let e = vetor(envp, &mut total)?;
        if a.is_empty() {
            a.push(String::new());
        }
        prepara(dirfd, caminho, a, e, flags & AT_SYMLINK_NOFOLLOW == 0)
    });
    match r {
        Ok(p) => {
            *PENDENTE.lock().expect("mutex de exec envenenado") = Some(Box::new(p));
            0
        }
        Err(e) => e,
    }
}

/// rip e rsp com que um contexto de exceção deve continuar para fazer a troca.
pub fn contexto_da_troca() -> (u64, u64) {
    // Como na entrada de uma função: rsp ≡ 8 (mod 16), com os 32 bytes de sombra acima.
    let rsp = (RSP_DO_LOADER.load(Ordering::Relaxed) & !15) - 40;
    (troca as *const () as u64, rsp)
}

/// Faz a troca a partir de um trampolim: sai da pilha do convidado e não volta.
pub fn continuar() -> ! {
    let (rip, rsp) = contexto_da_troca();
    // SAFETY: abaixo de RSP_DO_LOADER não há nada vivo; `troca` não retorna.
    unsafe {
        std::arch::asm!("mov rsp, rdx", "jmp rax", in("rax") rip, in("rdx") rsp,
            options(noreturn))
    }
}

extern "win64" fn troca() -> ! {
    let p = PENDENTE.lock().expect("mutex de exec envenenado").take();
    let Some(p) = p else {
        processo::morrer_por_sinal(11)
    };
    loader::substituir(*p)
}

#[cfg(test)]
mod tests {
    use super::shebang;

    #[test]
    fn shebang_junta_o_resto_num_argumento() {
        assert_eq!(shebang(b"\x7fELF"), None);
        assert_eq!(shebang(b"#!/bin/sh\necho"), Some(("/bin/sh".into(), None)));
        assert_eq!(
            shebang(b"#! /usr/bin/env  python3 -u \n"),
            Some(("/usr/bin/env".into(), Some("python3 -u".into())))
        );
    }
}
