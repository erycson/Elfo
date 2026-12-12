//! Usuário do convidado: ids reais, efetivos e salvos, grupos suplementares e a barreira de
//! permissão dos arquivos. Quem roda como root (o padrão) passa direto, sem custo: cada
//! verificação começa por um teste de um inteiro.

use crate::files::{self, S_IFDIR, S_IFMT, S_IFREG, Stat};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

const EPERM: i64 = 1;
const EACCES: i64 = 13;
const EINVAL: i64 = 22;
const EFAULT: i64 = 14;

pub const R: u32 = 4;
pub const W: u32 = 2;
pub const X: u32 = 1;

static UID: AtomicU32 = AtomicU32::new(0);
static EUID: AtomicU32 = AtomicU32::new(0);
static SUID: AtomicU32 = AtomicU32::new(0);
static GID: AtomicU32 = AtomicU32::new(0);
static EGID: AtomicU32 = AtomicU32::new(0);
static SGID: AtomicU32 = AtomicU32::new(0);
static GRUPOS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Verdadeiro para o root: nenhuma verificação de permissão.
pub fn raiz() -> bool {
    EUID.load(Relaxed) == 0
}

pub fn euid() -> u32 {
    EUID.load(Relaxed)
}

pub fn egid() -> u32 {
    EGID.load(Relaxed)
}

/// (uid, euid, suid, gid, egid, sgid)
pub fn ids() -> [u32; 6] {
    [
        UID.load(Relaxed),
        EUID.load(Relaxed),
        SUID.load(Relaxed),
        GID.load(Relaxed),
        EGID.load(Relaxed),
        SGID.load(Relaxed),
    ]
}

fn grupos() -> Vec<u32> {
    GRUPOS.lock().expect("grupos").clone()
}

fn linhas(arquivo: &str) -> Vec<Vec<String>> {
    let Ok(dados) = files::le_tudo(files::ops::AT_FDCWD, arquivo) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&dados)
        .lines()
        .map(|l| l.split(':').map(str::to_string).collect())
        .collect()
}

/// `user` do manifesto: `nome`, `uid`, `nome:grupo` ou `uid:gid`, resolvidos pelo /etc/passwd e
/// /etc/group da imagem. Um nome que não existe é erro, como no Docker.
pub fn define_usuario(user: &str) -> Result<(), String> {
    if user.is_empty() || user == "root" || user == "0" || user == "0:0" {
        return Ok(());
    }
    let (u, g) = match user.split_once(':') {
        Some((u, g)) => (u, Some(g)),
        None => (user, None),
    };
    let passwd = linhas("/etc/passwd");
    let grupos_arq = linhas("/etc/group");
    let (uid, gid_padrao, nome) = match u.parse::<u32>() {
        Ok(n) => {
            let l = passwd
                .iter()
                .find(|l| l.get(2).and_then(|x| x.parse().ok()) == Some(n));
            (
                n,
                l.and_then(|l| l.get(3)?.parse().ok()).unwrap_or(0),
                l.map(|l| l[0].clone()),
            )
        }
        Err(_) => {
            let l = passwd
                .iter()
                .find(|l| l.first().map(String::as_str) == Some(u))
                .ok_or_else(|| format!("user {u}: nao existe em /etc/passwd da imagem"))?;
            let n = l
                .get(2)
                .and_then(|x| x.parse().ok())
                .ok_or("passwd invalido")?;
            (
                n,
                l.get(3).and_then(|x| x.parse().ok()).unwrap_or(0),
                Some(l[0].clone()),
            )
        }
    };
    let gid = match g {
        None => gid_padrao,
        Some(g) => match g.parse::<u32>() {
            Ok(n) => n,
            Err(_) => grupos_arq
                .iter()
                .find(|l| l.first().map(String::as_str) == Some(g))
                .and_then(|l| l.get(2)?.parse().ok())
                .ok_or_else(|| format!("user {user}: o grupo {g} nao existe em /etc/group"))?,
        },
    };
    let mut suplementares = Vec::new();
    if g.is_none()
        && let Some(n) = &nome
    {
        for l in &grupos_arq {
            if l.get(3).is_some_and(|m| m.split(',').any(|x| x == n))
                && let Some(id) = l.get(2).and_then(|x| x.parse().ok())
            {
                suplementares.push(id);
            }
        }
    }
    for a in [&UID, &EUID, &SUID] {
        a.store(uid, Relaxed);
    }
    for a in [&GID, &EGID, &SGID] {
        a.store(gid, Relaxed);
    }
    *GRUPOS.lock().expect("grupos") = suplementares;
    Ok(())
}

/// O usuário pode fazer `quer` (bits R/W/X) num objeto com essa permissão?
pub fn permite(st: &Stat, quer: u32) -> bool {
    let euid = EUID.load(Relaxed);
    if euid == 0 {
        // Executar um arquivo comum exige ao menos um bit x, mesmo do root.
        return quer & X == 0 || st.mode & S_IFMT != S_IFREG || st.mode & 0o111 != 0;
    }
    let classe = if st.uid == euid {
        (st.mode >> 6) & 7
    } else if st.gid == EGID.load(Relaxed) || GRUPOS.lock().expect("grupos").contains(&st.gid) {
        (st.mode >> 3) & 7
    } else {
        st.mode & 7
    };
    classe & quer == quer
}

fn pai(g: &str) -> &str {
    match g.trim_end_matches('/').rfind('/') {
        Some(0) | None => "/",
        Some(i) => &g[..i],
    }
}

/// Todas as pastas do caminho (sem o último componente) precisam deixar passar (x).
fn busca(g: &str) -> Result<(), i64> {
    let mut acc = String::new();
    let comps: Vec<&str> = g.split('/').filter(|c| !c.is_empty()).collect();
    if let Ok(s) = files::ops::stat_guest("/")
        && !permite(&s, X)
    {
        return Err(-EACCES);
    }
    for c in &comps[..comps.len().saturating_sub(1)] {
        acc.push('/');
        acc.push_str(c);
        match files::ops::stat_guest(&acc) {
            Ok(s) if s.mode & S_IFMT == S_IFDIR && !permite(&s, X) => return Err(-EACCES),
            Ok(_) => {}
            // Quem não existe, o próprio sistema de arquivos reporta.
            Err(_) => return Ok(()),
        }
    }
    Ok(())
}

/// Abrir/criar/truncar: permissão no arquivo (ou, se vai nascer, na pasta).
pub fn abre(g: &str, flags: u64, existe: impl FnOnce() -> Option<Stat>) -> Result<(), i64> {
    if raiz() {
        return Ok(());
    }
    busca(g)?;
    const O_ACCMODE: u64 = 3;
    const O_TRUNC: u64 = 0o1000;
    match existe() {
        Some(s) => {
            let mut quer = match flags & O_ACCMODE {
                0 => R,
                1 => W,
                _ => R | W,
            };
            if flags & O_TRUNC != 0 {
                quer |= W;
            }
            if permite(&s, quer) {
                Ok(())
            } else {
                Err(-EACCES)
            }
        }
        None => pasta(g),
    }
}

/// Criar ou apagar um nome: a pasta do nome precisa de w e x.
pub fn pasta(g: &str) -> Result<(), i64> {
    if raiz() {
        return Ok(());
    }
    busca(g)?;
    match files::ops::stat_guest(pai(g)) {
        Ok(s) if !permite(&s, W | X) => Err(-EACCES),
        _ => Ok(()),
    }
}

/// Apagar ou renomear: além de w+x na pasta, o bit sticky (`/tmp`) limita a quem é dono.
pub fn apaga(g: &str) -> Result<(), i64> {
    if raiz() {
        return Ok(());
    }
    pasta(g)?;
    if let (Ok(p), Ok(a)) = (files::ops::stat_guest(pai(g)), files::ops::stat_guest(g))
        && p.mode & 0o1000 != 0
        && a.uid != euid()
        && p.uid != euid()
    {
        return Err(-EPERM);
    }
    Ok(())
}

/// chmod/chown/utime: chmod e utime pedem ser o dono; trocar o dono pede root; trocar o grupo,
/// ser o dono e pertencer ao grupo novo.
pub fn muda(g: &str, modo: bool, novo_dono: Option<(u32, u32)>) -> Result<(), i64> {
    if raiz() {
        return Ok(());
    }
    busca(g)?;
    let Ok(s) = files::ops::stat_guest(g) else {
        return Ok(());
    };
    if s.uid != euid() {
        return Err(-EPERM);
    }
    if let Some((u, gr)) = novo_dono {
        if u != u32::MAX && u != s.uid {
            return Err(-EPERM);
        }
        if gr != u32::MAX && gr != s.gid && gr != EGID.load(Relaxed) && !grupos().contains(&gr) {
            return Err(-EPERM);
        }
    }
    let _ = modo;
    Ok(())
}

/// access/faccessat: vale o uid e o gid reais.
pub fn acessa(st: &Stat, quer: u32) -> bool {
    let [uid, euid, _, gid, egid, _] = ids();
    if (uid, gid) == (euid, egid) {
        return permite(st, quer);
    }
    let (se, sg) = (EUID.swap(uid, Relaxed), EGID.swap(gid, Relaxed));
    let r = permite(st, quer);
    EUID.store(se, Relaxed);
    EGID.store(sg, Relaxed);
    r
}

/// setuid/setgid e as variantes; `gid` escolhe a família. -1 mantém o valor.
pub fn define(nr: u64, a: [u64; 3]) -> i64 {
    const SETUID: u64 = 105;
    const SETGID: u64 = 106;
    const SETREUID: u64 = 113;
    const SETREGID: u64 = 114;
    const SETRESUID: u64 = 117;
    const SETRESGID: u64 = 119;
    let gid = matches!(nr, SETGID | SETREGID | SETRESGID);
    let (r, e, s) = if gid {
        (&GID, &EGID, &SGID)
    } else {
        (&UID, &EUID, &SUID)
    };
    let v = |i: usize| (a[i] as u32 != u32::MAX).then_some(a[i] as u32);
    let (ur, ue, us) = (r.load(Relaxed), e.load(Relaxed), s.load(Relaxed));
    let privilegiado = EUID.load(Relaxed) == 0;
    let vale = |x: u32| privilegiado || x == ur || x == ue || x == us;
    match nr {
        SETUID | SETGID => {
            let Some(x) = v(0) else { return -EINVAL };
            if privilegiado {
                r.store(x, Relaxed);
                e.store(x, Relaxed);
                s.store(x, Relaxed);
            } else if x == ur || x == us {
                e.store(x, Relaxed);
            } else {
                return -EPERM;
            }
        }
        SETREUID | SETREGID => {
            let (nr_, ne) = (v(0), v(1));
            if nr_.is_some_and(|x| !(privilegiado || x == ur || x == ue))
                || ne.is_some_and(|x| !vale(x))
            {
                return -EPERM;
            }
            if let Some(x) = nr_ {
                r.store(x, Relaxed);
            }
            if let Some(x) = ne {
                e.store(x, Relaxed);
            }
            if nr_.is_some() || ne.is_some_and(|x| x != ur) {
                s.store(e.load(Relaxed), Relaxed);
            }
        }
        SETRESUID | SETRESGID => {
            let novos = [v(0), v(1), v(2)];
            if novos.iter().flatten().any(|&x| !vale(x)) {
                return -EPERM;
            }
            for (alvo, n) in [r, e, s].into_iter().zip(novos) {
                if let Some(x) = n {
                    alvo.store(x, Relaxed);
                }
            }
        }
        _ => return -EINVAL,
    }
    0
}

/// getresuid/getresgid.
pub fn le_res(gid: bool, ptrs: [u64; 3]) -> i64 {
    let i = ids();
    let base = if gid { 3 } else { 0 };
    for (k, p) in ptrs.into_iter().enumerate() {
        if p == 0 {
            return -EFAULT;
        }
        // SAFETY: uid_t/gid_t do convidado.
        unsafe { crate::mem::write(p, 4, u64::from(i[base + k])) };
    }
    0
}

pub fn getgroups(size: u64, lista: u64) -> i64 {
    let g = grupos();
    if size == 0 {
        return g.len() as i64;
    }
    if (size as usize) < g.len() {
        return -EINVAL;
    }
    for (i, x) in g.iter().enumerate() {
        // SAFETY: vetor de gid_t do convidado, com `size` posições.
        unsafe { crate::mem::write(lista + 4 * i as u64, 4, u64::from(*x)) };
    }
    g.len() as i64
}

pub fn setgroups(n: u64, lista: u64) -> i64 {
    if !raiz() {
        return -EPERM;
    }
    if n > 65536 {
        return -EINVAL;
    }
    let mut v = Vec::new();
    for i in 0..n {
        // SAFETY: vetor de gid_t do convidado.
        v.push(unsafe { crate::mem::read(lista + 4 * i, 4) } as u32);
    }
    *GRUPOS.lock().expect("grupos") = v;
    0
}
