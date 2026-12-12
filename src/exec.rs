//! execve no mesmo processo do Windows: o pid, os descritores e o diretório continuam; a imagem,
//! o heap, os mapeamentos e a pilha são trocados.
//!
//! Tudo que pode falhar é feito antes, com o programa antigo intacto. A troca roda fora da pilha
//! do convidado (que vai ser descartada), na pilha original do loader.

use crate::elf::{self, Elf};
use crate::files::{self, S_IFMT, S_IFREG, ops, ops::AT_FDCWD};
use crate::sys::errno::{E2BIG, EACCES, EFAULT, EINVAL, ELOOP, ENOENT, ENOEXEC};
use crate::{loader, mem, process, threads};
use std::sync::Mutex;

const AT_EMPTY_PATH: u64 = 0x1000;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const MAX_ARGUMENTS: usize = 2 << 20;
const MAX_SHEBANGS: usize = 4;
const MAX_TEXT: usize = 128 << 10;
const LINE_SHEBANG: usize = 256;

/// Programa lido e conferido, pronto para substituir o atual.
pub struct Program {
    /// Caminho do convidado, para /proc/self/exe.
    pub path: String,
    /// Nome do processo (comm).
    pub name: String,
    pub data: Vec<u8>,
    pub elf: Elf,
    /// Interpretador do PT_INTERP: (caminho, bytes, ELF).
    pub interp: Option<(String, Vec<u8>, Elf)>,
    pub argv: Vec<String>,
    pub envp: Vec<String>,
}

static PENDING: Mutex<Option<Box<Program>>> = Mutex::new(None);
/// Lê o ELF de `path` (do convidado) e o interpretador dele.
fn interpreter(guest: &str) -> Result<(String, Vec<u8>, Elf), i64> {
    let data = read_program(AT_FDCWD, guest, true)?;
    let elf = elf::parse(&data).map_err(|_| -ENOEXEC)?;
    if !elf.is_dyn() {
        return Err(-ENOEXEC);
    }
    Ok((guest.to_string(), data, elf))
}

/// Bytes de um arquivo executável do convidado (disco, temp FS ou /proc).
fn read_program(dirfd: u64, path: &str, follow: bool) -> Result<Vec<u8>, i64> {
    let st = ops::stat_at(dirfd, path, follow)?;
    if st.mode & S_IFMT != S_IFREG
        || st.mode & 0o111 == 0
        || !crate::cred::allow(&st, crate::cred::X)
    {
        return Err(-EACCES);
    }
    files::read_everything(dirfd, path)
}

/// `#!interpreter argumento`: o resto da linha é um argumento só, como no Linux.
fn shebang(data: &[u8]) -> Option<(String, Option<String>)> {
    let line = data.strip_prefix(b"#!")?;
    let line = &line[..line.len().min(LINE_SHEBANG)];
    let line = line.split(|&b| b == b'\n').next()?;
    let line = String::from_utf8_lossy(line);
    let line = line.trim_matches([' ', '\t', '\r']);
    let (interp, rest) = line.split_once([' ', '\t']).unwrap_or((line, ""));
    let rest = rest.trim_matches([' ', '\t']);
    Some((
        interp.to_string(),
        (!rest.is_empty()).then(|| rest.to_string()),
    ))
}

fn prepare(
    dirfd: u64,
    path: String,
    mut argv: Vec<String>,
    envp: Vec<String>,
    follow: bool,
) -> Result<Program, i64> {
    let mut current = path;
    let mut dirfd = dirfd;
    for _ in 0..=MAX_SHEBANGS {
        let data = read_program(dirfd, &current, follow)?;
        if let Some((interp, arg)) = shebang(&data) {
            if interp.is_empty() {
                return Err(-ENOEXEC);
            }
            let mut new = vec![interp.clone()];
            new.extend(arg);
            new.push(current.clone());
            new.extend(argv.into_iter().skip(1));
            argv = new;
            current = interp;
            dirfd = AT_FDCWD;
            continue;
        }
        let elf = elf::parse(&data).map_err(|_| -ENOEXEC)?;
        let interp = match &elf.interp {
            Some(g) => Some(interpreter(g)?),
            None => None,
        };
        let name = current.rsplit('/').next().unwrap_or_default().to_string();
        // /proc/self/exe aponta para o executável de verdade, não para o próprio link.
        let path = ops::absolute_with_links(dirfd, &current, true)?;
        return Ok(Program {
            path,
            name,
            data,
            elf,
            interp,
            argv,
            envp,
        });
    }
    Err(-ELOOP)
}

/// Programa do convidado já conferido, para um processo novo (HEALTHCHECK).
pub fn program(path: String, argv: Vec<String>, envp: Vec<String>) -> Result<Program, i64> {
    prepare(AT_FDCWD, path, argv, envp, true)
}

/// Vetor de strings terminado em NULL. Ponteiro nulo vale vetor vazio, como no Linux.
fn vector(mut p: u64, total: &mut usize) -> Result<Vec<String>, i64> {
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
        let s = unsafe { mem::cstr(s, MAX_TEXT) };
        *total += s.len() + 9;
        if *total > MAX_ARGUMENTS {
            return Err(-E2BIG);
        }
        v.push(s);
        p += 8;
    }
}

/// execve / execveat. Em sucesso devolve 0 e deixa a troca pendente.
pub fn execve(dirfd: u64, path: u64, argv: u64, envp: u64, flags: u64) -> i64 {
    if flags & !(AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW) != 0 {
        return -EINVAL;
    }
    if path == 0 {
        return -EFAULT;
    }
    // SAFETY: string C do convidado.
    let mut path = unsafe { mem::cstr(path, MAX_TEXT) };
    if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return -ENOENT;
        }
        path = format!("/proc/self/fd/{dirfd}");
    }
    let mut total = 0;
    let r = vector(argv, &mut total).and_then(|mut a| {
        let e = vector(envp, &mut total)?;
        if a.is_empty() {
            a.push(String::new());
        }
        prepare(dirfd, path, a, e, flags & AT_SYMLINK_NOFOLLOW == 0)
    });
    match r {
        Ok(p) => {
            *PENDING.lock().expect("mutex de exec envenenado") = Some(Box::new(p));
            0
        }
        Err(e) => e,
    }
}

/// Faz a troca, já fora da pilha do convidado.
pub extern "win64" fn swap() -> ! {
    let p = {
        let _d = threads::enter();
        // As outras threads do programa antigo deixam de existir.
        threads::end_other();
        PENDING.lock().expect("mutex de exec envenenado").take()
    };
    let Some(p) = p else {
        process::die_by_signal(11)
    };
    loader::replace(*p)
}

#[cfg(test)]
mod tests {
    use super::shebang;

    #[test]
    fn shebang_joins_the_rest_into_one_argument() {
        assert_eq!(shebang(b"\x7fELF"), None);
        assert_eq!(shebang(b"#!/bin/sh\necho"), Some(("/bin/sh".into(), None)));
        assert_eq!(
            shebang(b"#! /usr/bin/env  python3 -u \n"),
            Some(("/usr/bin/env".into(), Some("python3 -u".into())))
        );
    }
}
