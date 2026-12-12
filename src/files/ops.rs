//! Operações por caminho: resolução (diretório corrente, ".." e links simbólicos), `stat`,
//! criação, remoção, renomeação, atributos e travas.

use super::inotify;
use super::meta::{Meta, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat, Tempo};
use super::{
    Fd, RamEntry, Table, disco, io_errno, is_proc, ram_is_dir, ram_key, resolve, volume_de,
    volume_ro, with,
};
use crate::procfs;
use crate::ram::RamNode;
use crate::sys::errno::{
    EACCES, EBADF, EBUSY, EEXIST, EINVAL, EISDIR, ELOOP, ENOENT, ENOTDIR, ENOTEMPTY, EPERM, EROFS,
    EXDEV,
};
use std::sync::Arc;

pub const AT_FDCWD: u64 = (-100i64) as u64;
const MAX_LINKS: u32 = 40;

/// Alvo, se o caminho (normalizado, sem links antes do fim) é um link simbólico.
fn alvo_do_link(t: &Table, guest: &str) -> Option<String> {
    if is_proc(guest) {
        return None;
    }
    if let Some(key) = ram_key(t, guest) {
        return match t.ram.get(&key) {
            Some(RamEntry::Link(_, alvo)) => Some(alvo),
            _ => None,
        };
    }
    if super::sobre::de(guest).is_some() {
        return None;
    }
    let path = resolve(&t.root, guest).ok()?;
    disco::le_link(&path).ok()
}

/// Caminho absoluto do convidado, resolvendo "..", e os links simbólicos dos componentes. No
/// disco cada componente custa uma consulta, então só se olha com `tudo` (ou quando há "..").
fn percorre(
    t: &Table,
    base: &str,
    path: &str,
    segue_ultimo: bool,
    tudo: bool,
) -> Result<String, i64> {
    if path.is_empty() {
        return Err(-ENOENT);
    }
    // Dentro de um `chroot` a raiz é o diretório da jaula: o ".." não passa dela, e um caminho
    // ou link absoluto recomeça nela.
    let jaula: Vec<String> = t
        .jail
        .split('/')
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect();
    let junto = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("{}/{path}", base.trim_end_matches('/'))
    };
    let olha_disco = tudo || junto.split('/').any(|c| c == "..");
    let mut fila: Vec<String> = junto.split('/').rev().map(str::to_string).collect();
    let mut feito: Vec<String> = if path.starts_with('/') {
        jaula.clone()
    } else {
        Vec::new()
    };
    let mut links = 0;
    while let Some(c) = fila.pop() {
        match c.as_str() {
            "" | "." => {}
            ".." => {
                if feito != jaula {
                    feito.pop();
                }
            }
            _ => {
                feito.push(c);
                let ultimo = fila.iter().all(|c| c.is_empty() || c == ".");
                if ultimo && !segue_ultimo {
                    continue;
                }
                let atual = format!("/{}", feito.join("/"));
                if !olha_disco && ram_key(t, &atual).is_none() {
                    continue;
                }
                if let Some(alvo) = alvo_do_link(t, &atual) {
                    links += 1;
                    if links > MAX_LINKS {
                        return Err(-ELOOP);
                    }
                    feito.pop();
                    if alvo.starts_with('/') {
                        feito.clone_from(&jaula);
                    }
                    fila.extend(alvo.split('/').rev().map(str::to_string));
                }
            }
        }
    }
    Ok(format!("/{}", feito.join("/")))
}

/// Base de um caminho relativo: o diretório corrente ou o do descritor `dirfd`.
fn base_de(t: &Table, dirfd: u64, path: &str) -> Result<String, i64> {
    if path.starts_with('/') || dirfd as u32 == AT_FDCWD as u32 {
        return Ok(t.cwd.clone());
    }
    match t.fds.get(dirfd as usize) {
        Some(Some(Fd::Dir { name, .. })) => Ok(name.clone()),
        Some(Some(_)) => Err(-ENOTDIR),
        _ => Err(-EBADF),
    }
}

/// Resolve (dirfd, path) para um caminho absoluto. `segue`: seguir o link do último componente.
pub fn absoluto(dirfd: u64, path: &str, segue: bool) -> Result<String, i64> {
    with(|t| {
        let base = base_de(t, dirfd, path)?;
        percorre(t, &base, path, segue, false)
    })
}

/// Como `absoluto`, mas olhando links também nos componentes do disco (usado ao repetir uma
/// operação que não achou o caminho).
pub fn absoluto_com_links(dirfd: u64, path: &str, segue: bool) -> Result<String, i64> {
    with(|t| {
        let base = base_de(t, dirfd, path)?;
        percorre(t, &base, path, segue, true)
    })
}

/// Executa `f` sobre o caminho resolvido; se ele não existir, tenta de novo seguindo os links
/// do disco. Assim o caminho sem links não paga consultas a mais.
pub fn com_caminho<T>(
    dirfd: u64,
    path: &str,
    segue: bool,
    mut f: impl FnMut(&str) -> Result<T, i64>,
) -> Result<T, i64> {
    let primeiro = absoluto(dirfd, path, segue)?;
    match f(&primeiro) {
        Err(e) if e == -ENOENT || e == -ENOTDIR || e == -ELOOP || e == -EACCES => {
            let segundo = absoluto_com_links(dirfd, path, segue)?;
            if segundo == primeiro {
                Err(e)
            } else {
                f(&segundo)
            }
        }
        r => r,
    }
}

/// `lstat` de um caminho já resolvido.
pub fn stat_guest(guest: &str) -> Result<Stat, i64> {
    if is_proc(guest) {
        return super::stat_proc(guest);
    }
    if let Some(s) = super::dev_stat(guest) {
        return Ok(s);
    }
    let r = with(|t| {
        if let Some(key) = ram_key(t, guest) {
            return match t.ram.get(&key) {
                Some(RamEntry::File(n)) => Ok(n.meta.stat(n.size())),
                Some(RamEntry::Dir(m)) => Ok(m.meta.stat(4096)),
                Some(RamEntry::Link(m, alvo)) => Ok(m.meta.stat(alvo.len() as u64)),
                None => Err(-ENOENT),
            };
        }
        if let Some(n) = super::sobre::de(guest) {
            return Ok(super::sobre::stat(&n));
        }
        let path = resolve(&t.root, guest)?;
        disco::stat(&path).map_err(|e| io_errno(&e))
    });
    match r {
        Err(e) if e == -ENOENT => super::etc::gerado(guest).map_or(Err(e), |d| {
            let ino = super::ident(std::path::Path::new(guest));
            Ok(Stat::simples(S_IFREG | 0o644, d.len() as u64, ino))
        }),
        r => r,
    }
}

/// stat/lstat/fstatat.
pub fn stat_at(dirfd: u64, path: &str, segue: bool) -> Result<Stat, i64> {
    com_caminho(dirfd, path, segue, |g| {
        if !segue && let Some(alvo) = is_proc(g).then(|| procfs::link(g)).flatten() {
            let ino = super::ident(std::path::Path::new(g));
            return Ok(Stat::simples(S_IFLNK | 0o777, alvo.len() as u64, ino));
        }
        let s = stat_guest(g)?;
        // Um link que só foi visto agora precisa ser seguido na segunda tentativa.
        if segue && s.mode & S_IFMT == S_IFLNK && !is_proc(g) {
            return Err(-ELOOP);
        }
        Ok(s)
    })
}

/// Diretório pai de um caminho em RAM precisa existir, como no Linux.
pub(super) fn exige_pai(t: &Table, key: &str) -> Result<(), i64> {
    let pai = match key.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &key[..i],
    };
    if ram_is_dir(t, pai) || t.tmpfs.iter().any(|p| p == key) {
        Ok(())
    } else if t.ram.contains_key(pai) {
        Err(-ENOTDIR)
    } else {
        Err(-ENOENT)
    }
}

/// Como `com_caminho`, e se deu certo avisa o inotify com o caminho em que a operação valeu.
fn com_aviso(
    dirfd: u64,
    path: &str,
    segue: bool,
    aviso: impl Fn(&str),
    mut f: impl FnMut(&str) -> Result<(), i64>,
) -> Result<(), i64> {
    let mut feito = String::new();
    let r = com_caminho(dirfd, path, segue, |g| {
        let r = f(g);
        if r.is_ok() {
            feito = g.to_string();
        }
        r
    });
    if r.is_ok() {
        aviso(&feito);
    }
    r
}

fn nao_virtual(guest: &str) -> Result<(), i64> {
    if is_proc(guest) {
        Err(-EACCES)
    } else if volume_ro(guest) {
        Err(-EROFS)
    } else {
        Ok(())
    }
}

pub fn mkdir(dirfd: u64, path: &str, mode: u32) -> Result<(), i64> {
    com_aviso(
        dirfd,
        path,
        false,
        |g| inotify::evento(inotify::IN_CREATE, g, true),
        |g| {
            nao_virtual(g)?;
            crate::cred::pasta(g)?;
            with(|t| {
                let mode = mode & 0o7777 & !t.umask;
                if let Some(key) = ram_key(t, g) {
                    if t.ram.contains_key(&key) {
                        return Err(-EEXIST);
                    }
                    exige_pai(t, &key)?;
                    t.ram
                        .insert(key, RamEntry::Dir(RamNode::novo(S_IFDIR | mode)));
                    return Ok(());
                }
                let p = resolve(&t.root, g)?;
                crate::hostfs::create_dir(&p).map_err(|e| io_errno(&e))?;
                if mode != 0o755 {
                    disco::muda_modo(&p, mode).map_err(|e| io_errno(&e))?;
                }
                if !crate::cred::raiz() {
                    disco::muda_dono(&p, crate::cred::euid(), crate::cred::egid())
                        .map_err(|e| io_errno(&e))?;
                }
                Ok(())
            })
        },
    )
}

fn tem_filhos(t: &Table, key: &str) -> bool {
    let prefixo = format!("{key}/");
    !t.ram.caminhos(&prefixo).is_empty()
}

/// unlink (`dir` falso) e rmdir (`dir` verdadeiro).
pub fn remove(dirfd: u64, path: &str, dir: bool) -> Result<(), i64> {
    com_aviso(
        dirfd,
        path,
        false,
        |g| inotify::apagado(g, dir),
        |g| {
            nao_virtual(g)?;
            crate::cred::apaga(g)?;
            with(|t| {
                if let Some(key) = ram_key(t, g) {
                    if t.tmpfs.contains(&key) {
                        return Err(if dir { -EBUSY } else { -EISDIR });
                    }
                    return match t.ram.get(&key) {
                        None => Err(-ENOENT),
                        Some(RamEntry::Dir(_)) if !dir => Err(-EISDIR),
                        Some(RamEntry::Dir(_)) if tem_filhos(t, &key) => Err(-ENOTEMPTY),
                        Some(RamEntry::File(_) | RamEntry::Link(..)) if dir => Err(-ENOTDIR),
                        Some(_) => {
                            if let Some(RamEntry::File(n)) = t.ram.remove(&key) {
                                n.meta.muda(|a| a.nlink = a.nlink.saturating_sub(1));
                            }
                            Ok(())
                        }
                    };
                }
                if !dir && super::sobre::remove(g) {
                    return Ok(());
                }
                let p = resolve(&t.root, g)?;
                if dir {
                    super::sobre::antes_dir(&p)?;
                }
                let s = disco::stat(&p).map_err(|e| io_errno(&e))?;
                if s.eh_dir() != dir {
                    return Err(if dir { -ENOTDIR } else { -EISDIR });
                }
                let r = if dir {
                    crate::hostfs::remove_dir(&p)
                } else {
                    // Link simbólico nativo para diretório: o Windows o remove como diretório.
                    crate::hostfs::remove_file(&p).or_else(|e| {
                        if s.mode & S_IFMT == S_IFLNK {
                            crate::hostfs::remove_dir(&p)
                        } else {
                            Err(e)
                        }
                    })
                };
                r.map_err(|e| io_errno(&e))
            })
        },
    )
}

pub fn rename(
    de_fd: u64,
    de: &str,
    para_fd: u64,
    para: &str,
    sem_substituir: bool,
) -> Result<(), i64> {
    let origem = absoluto_com_links(de_fd, de, false)?;
    let destino = absoluto_com_links(para_fd, para, false)?;
    nao_virtual(&origem)?;
    nao_virtual(&destino)?;
    crate::cred::apaga(&origem)?;
    crate::cred::pasta(&destino)?;
    if destino.starts_with(&format!("{origem}/")) {
        return Err(-EINVAL);
    }
    let dir = inotify::ativo() && stat_guest(&origem).is_ok_and(|s| s.eh_dir());
    let r = with(|t| match (ram_key(t, &origem), ram_key(t, &destino)) {
        (Some(a), Some(b)) => rename_ram(t, &a, &b, sem_substituir),
        (None, None) => {
            if let Some(r) = super::sobre::renomeia(&origem, &destino, sem_substituir) {
                return r;
            }
            let a = resolve(&t.root, &origem)?;
            let b = resolve(&t.root, &destino)?;
            super::sobre::antes_dir(&a)?;
            let sa = disco::stat(&a).map_err(|e| io_errno(&e))?;
            if let Ok(sb) = disco::stat(&b) {
                if sem_substituir {
                    return Err(-EEXIST);
                }
                if sa.ino == sb.ino {
                    return Ok(());
                }
                match (sa.eh_dir(), sb.eh_dir()) {
                    (false, true) => return Err(-EISDIR),
                    (true, false) => return Err(-ENOTDIR),
                    // O Windows não substitui diretório; o Linux substitui o que está vazio.
                    (true, true) => crate::hostfs::remove_dir(&b).map_err(|e| io_errno(&e))?,
                    (false, false) => {}
                }
            }
            crate::hostfs::rename(&a, &b).map_err(|e| io_errno(&e))
        }
        _ => Err(-EXDEV),
    });
    if r.is_ok() && origem != destino {
        inotify::renomeado(&origem, &destino, dir);
    }
    r
}

fn rename_ram(t: &mut Table, a: &str, b: &str, sem_substituir: bool) -> Result<(), i64> {
    if t.tmpfs.iter().any(|p| p == a || p == b) {
        return Err(-EBUSY);
    }
    let origem_dir = match t.ram.get(a) {
        None => return Err(-ENOENT),
        Some(e) => matches!(e, RamEntry::Dir(_)),
    };
    exige_pai(t, b)?;
    if let Some(alvo) = &t.ram.get(b) {
        if sem_substituir {
            return Err(-EEXIST);
        }
        if let (Some(RamEntry::File(x)), RamEntry::File(y)) = (t.ram.get(a), alvo)
            && Arc::ptr_eq(&x, y)
        {
            return Ok(());
        }
        match (origem_dir, matches!(alvo, RamEntry::Dir(_))) {
            (false, true) => return Err(-EISDIR),
            (true, false) => return Err(-ENOTDIR),
            (true, true) if tem_filhos(t, b) => return Err(-ENOTEMPTY),
            _ => {}
        }
        if let Some(RamEntry::File(n)) = t.ram.remove(b) {
            n.meta.muda(|x| x.nlink = x.nlink.saturating_sub(1));
        }
    }
    let prefixo = format!("{a}/");
    let filhos = t.ram.caminhos(&prefixo);
    for k in filhos.into_iter().chain([a.to_string()]) {
        if let Some(e) = t.ram.remove(&k) {
            t.ram.insert(format!("{b}{}", &k[a.len()..]), e);
        }
    }
    Ok(())
}

/// Hard link.
pub fn link(de_fd: u64, de: &str, para_fd: u64, para: &str) -> Result<(), i64> {
    let origem = absoluto_com_links(de_fd, de, false)?;
    let destino = absoluto_com_links(para_fd, para, false)?;
    nao_virtual(&origem)?;
    nao_virtual(&destino)?;
    crate::cred::pasta(&destino)?;
    // Dois nomes para o mesmo arquivo: o cache de volume não distingue os dois caminhos.
    crate::files::cache::desliga_global("link duro");
    let r = with(|t| match (ram_key(t, &origem), ram_key(t, &destino)) {
        (Some(a), Some(b)) => {
            let n = match t.ram.get(&a) {
                Some(RamEntry::File(n)) => n,
                Some(RamEntry::Dir(_)) => return Err(-EPERM),
                // Um link simbólico não é duplicado: o inode é do próprio link.
                Some(RamEntry::Link(..)) => return Err(-EPERM),
                None => return Err(-ENOENT),
            };
            if t.ram.contains_key(&b) {
                return Err(-EEXIST);
            }
            exige_pai(t, &b)?;
            n.meta.muda(|x| x.nlink += 1);
            t.ram.insert(b, RamEntry::File(n));
            Ok(())
        }
        (None, None) => {
            let a = resolve(&t.root, &origem)?;
            let b = resolve(&t.root, &destino)?;
            if disco::stat(&a).map_err(|e| io_errno(&e))?.eh_dir() {
                return Err(-EPERM);
            }
            crate::hostfs::hard_link(a, b).map_err(|e| io_errno(&e))
        }
        _ => Err(-EXDEV),
    });
    if r.is_ok() {
        inotify::evento(inotify::IN_CREATE, &destino, false);
    }
    r
}

pub fn symlink(alvo: &str, dirfd: u64, path: &str) -> Result<(), i64> {
    if alvo.is_empty() {
        return Err(-ENOENT);
    }
    com_aviso(
        dirfd,
        path,
        false,
        |g| inotify::evento(inotify::IN_CREATE, g, false),
        |g| {
            nao_virtual(g)?;
            with(|t| {
                if let Some(key) = ram_key(t, g) {
                    if t.ram.contains_key(&key) {
                        return Err(-EEXIST);
                    }
                    exige_pai(t, &key)?;
                    let m = RamNode::novo(S_IFLNK | 0o777);
                    m.define_alvo(alvo);
                    t.ram.insert(key, RamEntry::Link(m, alvo.to_string()));
                    return Ok(());
                }
                let p = resolve(&t.root, g)?;
                let limite = volume_de(g).map_or_else(|| t.root.clone(), |(v, _)| v.host.clone());
                disco::cria_link(&p, alvo, &limite).map_err(|e| io_errno(&e))
            })
        },
    )
}

pub fn readlink(dirfd: u64, path: &str) -> Result<String, i64> {
    com_caminho(dirfd, path, false, |g| {
        if is_proc(g) {
            return procfs::link(g).ok_or(-EINVAL);
        }
        let existe = stat_guest(g)?;
        if existe.mode & S_IFMT != S_IFLNK {
            return Err(-EINVAL);
        }
        with(|t| alvo_do_link(t, g)).ok_or(-EINVAL)
    })
}

/// Atributos a mudar em um caminho já resolvido.
#[derive(Clone, Copy)]
pub enum Muda {
    Modo(u32),
    Dono(u32, u32),
    Tempos(Option<Tempo>, Option<Tempo>),
}

fn muda_meta(m: &Meta, muda: Muda) {
    m.muda(|a| match muda {
        Muda::Modo(p) => a.mode = (a.mode & S_IFMT) | (p & 0o7777),
        Muda::Dono(u, g) => {
            if u != u32::MAX {
                a.uid = u;
            }
            if g != u32::MAX {
                a.gid = g;
            }
        }
        Muda::Tempos(at, mt) => {
            a.atime = at.unwrap_or(a.atime);
            a.mtime = mt.unwrap_or(a.mtime);
        }
    });
}

fn muda_guest(g: &str, muda: Muda) -> Result<(), i64> {
    let r = muda_guest_sem_aviso(g, muda);
    if r.is_ok() {
        inotify::evento(inotify::IN_ATTRIB, g, false);
    }
    r
}

fn muda_guest_sem_aviso(g: &str, muda: Muda) -> Result<(), i64> {
    nao_virtual(g)?;
    crate::cred::muda(
        g,
        matches!(muda, Muda::Modo(_)),
        if let Muda::Dono(u, gr) = muda {
            Some((u, gr))
        } else {
            None
        },
    )?;
    if super::dev_stat(g).is_some() {
        return Ok(());
    }
    with(|t| {
        if let Some(key) = ram_key(t, g) {
            return match t.ram.get(&key) {
                Some(RamEntry::File(n)) => {
                    muda_meta(&n.meta, muda);
                    Ok(())
                }
                Some(RamEntry::Dir(m) | RamEntry::Link(m, _)) => {
                    muda_meta(&m.meta, muda);
                    Ok(())
                }
                None => Err(-ENOENT),
            };
        }
        let p = resolve(&t.root, g)?;
        let r = match muda {
            Muda::Modo(m) => disco::muda_modo(&p, m),
            Muda::Dono(u, g) => disco::muda_dono(&p, u, g),
            Muda::Tempos(a, m) => disco::muda_tempos(&p, a, m),
        };
        r.map_err(|e| io_errno(&e))
    })
}

/// chmod, chown e utime por caminho.
pub fn muda_at(dirfd: u64, path: &str, segue: bool, muda: Muda) -> Result<(), i64> {
    com_caminho(dirfd, path, segue, |g| muda_guest(g, muda))
}

/// fchmod, fchown e futimens.
pub fn muda_fd(fd: u64, muda: Muda) -> Result<(), i64> {
    let nome = with(|t| match t.fds.get(fd as usize) {
        Some(Some(Fd::Ram { node, name, .. })) => {
            muda_meta(&node.meta, muda);
            inotify::evento(inotify::IN_ATTRIB, name, false);
            Ok(None)
        }
        Some(Some(Fd::File { name, .. } | Fd::Dir { name, .. })) => Ok(Some(name.clone())),
        Some(Some(_)) => Ok(None),
        _ => Err(-EBADF),
    })?;
    nome.map_or(Ok(()), |g| muda_guest(&g, muda))
}

pub fn chdir(path: &str) -> Result<(), i64> {
    let destino = com_caminho(AT_FDCWD, path, true, |g| {
        if stat_guest(g)?.eh_dir() {
            Ok(g.to_string())
        } else {
            Err(-ENOTDIR)
        }
    })?;
    with(|t| t.cwd = destino);
    Ok(())
}

pub fn fchdir(fd: u64) -> Result<(), i64> {
    with(|t| match t.fds.get(fd as usize) {
        Some(Some(Fd::Dir { name, .. })) => {
            t.cwd = name.clone();
            Ok(())
        }
        Some(Some(_)) => Err(-ENOTDIR),
        _ => Err(-EBADF),
    })
}

pub fn cwd() -> String {
    with(|t| t.fora_da_raiz(&t.cwd))
}

/// chroot(path): a raiz do convidado passa a ser o diretório `path`.
pub fn chroot(path: &str) -> Result<(), i64> {
    let destino = com_caminho(AT_FDCWD, path, true, |g| {
        if stat_guest(g)?.eh_dir() {
            Ok(g.to_string())
        } else {
            Err(-ENOTDIR)
        }
    })?;
    with(|t| t.jail = destino.trim_end_matches('/').to_string());
    Ok(())
}

/// Troca a máscara de criação e devolve a anterior.
pub fn umask(novo: u32) -> u32 {
    with(|t| std::mem::replace(&mut t.umask, novo & 0o777))
}

/// truncate(path, len).
pub fn truncate_path(path: &str, len: u64) -> Result<(), i64> {
    com_caminho(AT_FDCWD, path, true, |g| {
        nao_virtual(g)?;
        let alvo = with(|t| {
            if let Some(key) = ram_key(t, g) {
                return match t.ram.get(&key) {
                    Some(RamEntry::File(n)) => Ok(Ok(n)),
                    Some(RamEntry::Dir(_)) => Err(-EISDIR),
                    _ => Err(-ENOENT),
                };
            }
            resolve(&t.root, g).map(Err)
        })?;
        let r = match alvo {
            Ok::<Arc<RamNode>, _>(n) => n.set_len(len),
            Err(p) => crate::hostfs::Abre::novo()
                .write(true)
                .open(p)
                .and_then(|f| crate::mm::com_disco_solto(|| f.set_len(len)))
                .map_err(|e| io_errno(&e)),
        };
        if r.is_ok() {
            inotify::evento(inotify::IN_MODIFY, g, false);
        }
        r
    })
}

/// mknod: arquivo comum, FIFO e o nó de socket; dispositivos dão EPERM (só root os cria).
pub fn mknod(dirfd: u64, path: &str, mode: u32) -> Result<(), i64> {
    // S_IFSOCK é o nó criado pelo bind de um socket AF_UNIX.
    const S_IFSOCK: u32 = 0o140000;
    const S_IFIFO: u32 = 0o010000;
    let tipo = match mode & S_IFMT {
        0 | S_IFREG => S_IFREG,
        S_IFSOCK => S_IFSOCK,
        S_IFIFO => S_IFIFO,
        _ => return Err(-EPERM),
    };
    com_aviso(
        dirfd,
        path,
        false,
        |g| inotify::evento(inotify::IN_CREATE, g, false),
        |g| {
            nao_virtual(g)?;
            with(|t| {
                let perm = mode & 0o7777 & !t.umask;
                if let Some(key) = ram_key(t, g) {
                    if t.ram.contains_key(&key) {
                        return Err(-EEXIST);
                    }
                    exige_pai(t, &key)?;
                    let n = RamNode::new();
                    n.meta.muda(|a| a.mode = tipo | perm);
                    t.ram.insert(key, RamEntry::File(n));
                    return Ok(());
                }
                let p = resolve(&t.root, g)?;
                let f = super::disco::cria_novo(&p).map_err(|e| io_errno(&e))?;
                if tipo != S_IFREG {
                    super::disco::grava_modo(&p, &f, tipo | perm).map_err(|e| io_errno(&e))?;
                }
                Ok(())
            })
        },
    )
}
