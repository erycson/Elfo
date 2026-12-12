//! Metadados e operações de arquivo do disco pelo NTDLL. Links simbólicos relativos, dentro do
//! mesmo volume e com alvo existente, viram links nativos do Windows (o `readlink` devolve o
//! texto do Linux); sem permissão do Windows para isso o convidado recebe `EPERM`. Os demais
//! (absolutos, alvo ainda inexistente, volume diferente) usam o reparse `LX_SYMLINK` do WSL, que
//! o NTFS guarda sem exigir privilégio. Permissões e dono ficam na
//! tabela virtual (`permissoes`); os EA do WSL (`$LXMOD`, `$LXUID`, `$LXGID`) só são lidos,
//! para arquivos que já os tinham.

use super::meta::{Stat, Tempo};
use super::permissoes;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{HANDLE, NTSTATUS, RtlNtStatusToDosError};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};

const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
const FILE_READ_EA: u32 = 0x8;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE: u32 = 0x400;
const TAG_LX_SYMLINK: u32 = 0xA000_001D;
const TAG_SYMLINK: u32 = 0xA000_000C;
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
const FSCTL_SET_ZERO_DATA: u32 = 0x0009_80C8;
const FILE_STAT_LX_INFORMATION: u32 = 70;
const LX_HAS_UID: u32 = 1;
const LX_HAS_GID: u32 = 2;
const LX_HAS_MODE: u32 = 4;
/// Intervalos de 100 ns entre 1601 (época do NT) e 1970.
const EPOCA: i64 = 116_444_736_000_000_000;

#[repr(C)]
#[derive(Default)]
struct StatLx {
    file_id: i64,
    criacao: i64,
    acesso: i64,
    escrita: i64,
    mudanca: i64,
    alocado: i64,
    tamanho: i64,
    atributos: u32,
    tag: u32,
    links: u32,
    acesso_efetivo: u32,
    lx_flags: u32,
    uid: u32,
    gid: u32,
    mode: u32,
    major: u32,
    minor: u32,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    pub(super) fn NtQueryInformationFile(
        file: HANDLE,
        io: *mut IO_STATUS_BLOCK,
        info: *mut c_void,
        len: u32,
        class: u32,
    ) -> NTSTATUS;
}

fn handle(f: &File) -> HANDLE {
    f.as_raw_handle() as HANDLE
}

fn nt(st: NTSTATUS) -> io::Result<()> {
    if st >= 0 {
        Ok(())
    } else {
        // SAFETY: conversão pura de código.
        let e = unsafe { RtlNtStatusToDosError(st) };
        Err(io::Error::from_raw_os_error(e as i32))
    }
}

/// Abre o próprio objeto (arquivo, diretório ou link), sem seguir reparse points.
fn abre(path: &Path, acesso: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(acesso)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(path)
}

fn tempo(t: i64) -> Tempo {
    let d = (t - EPOCA).max(0);
    Tempo {
        seg: d / 10_000_000,
        nano: (d % 10_000_000) * 100,
    }
}

/// `stat` de um arquivo já aberto, numa só consulta ao kernel.
pub fn stat_handle(f: &File) -> io::Result<Stat> {
    le_stat(f).map(|(s, _, _)| s)
}

/// O `stat` com a identidade do NTFS (`FileId` e data de criação) que chaveia as permissões.
fn le_stat(f: &File) -> io::Result<(Stat, u64, i64)> {
    let mut s = StatLx::default();
    // SAFETY: a estrutura é só de inteiros.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: handle válido e buffer do tamanho da classe pedida.
    nt(unsafe {
        NtQueryInformationFile(
            handle(f),
            &mut io,
            (&raw mut s).cast(),
            size_of::<StatLx>() as u32,
            FILE_STAT_LX_INFORMATION,
        )
    })?;
    let link = s.atributos & ATTR_REPARSE != 0 && matches!(s.tag, TAG_LX_SYMLINK | TAG_SYMLINK);
    let dir = !link && s.atributos & ATTR_DIRECTORY != 0;
    let (tipo, perm) = if link {
        (super::meta::S_IFLNK, 0o777)
    } else if dir {
        (super::meta::S_IFDIR, 0o755)
    } else if s.lx_flags & LX_HAS_MODE != 0
        && matches!(s.mode & super::meta::S_IFMT, 0o140000 | 0o010000)
    {
        // Nó de socket AF_UNIX (criado pelo bind) ou de FIFO.
        (s.mode & super::meta::S_IFMT, 0o755)
    } else {
        // O Windows não tem bit de execução: sem $LXMOD, todo arquivo é executável.
        (super::meta::S_IFREG, 0o755)
    };
    let perm = if s.lx_flags & LX_HAS_MODE != 0 {
        s.mode & 0o7777
    } else {
        perm
    };
    // A tabela virtual vence o EA do WSL.
    let reg = super::permissoes::consulta(s.file_id as u64, s.criacao);
    let (tipo, perm) = match reg.filter(|r| r.tem(permissoes::TEM_MODO)) {
        Some(r) => {
            let t = r.mode & super::meta::S_IFMT;
            let especial = matches!(t, 0o140000 | 0o010000) && !link && !dir;
            (if especial { t } else { tipo }, r.mode & 0o7777)
        }
        None => (tipo, perm),
    };
    let size = if link {
        le_link_handle(f).map_or(0, |t| t.len() as u64)
    } else if dir {
        4096
    } else {
        s.tamanho as u64
    };
    let uid = match reg.filter(|r| r.tem(permissoes::TEM_UID)) {
        Some(r) => r.uid,
        None if s.lx_flags & LX_HAS_UID != 0 => s.uid,
        None => 0,
    };
    let gid = match reg.filter(|r| r.tem(permissoes::TEM_GID)) {
        Some(r) => r.gid,
        None if s.lx_flags & LX_HAS_GID != 0 => s.gid,
        None => 0,
    };
    let st = Stat {
        dev: 1,
        mode: tipo | perm,
        nlink: u64::from(s.links.max(1)),
        uid,
        gid,
        size,
        ino: (s.file_id as u64) | 1,
        rdev: 0,
        blocks: if dir {
            8
        } else {
            (s.alocado as u64).div_ceil(512)
        },
        atime: tempo(s.acesso),
        mtime: tempo(s.escrita),
        ctime: tempo(s.mudanca),
    };
    Ok((st, s.file_id as u64, s.criacao))
}

/// `lstat` de um caminho do host.
pub fn stat(path: &Path) -> io::Result<Stat> {
    stat_handle(
        &abre(path, FILE_READ_ATTRIBUTES | FILE_READ_EA)
            .or_else(|_| abre(path, FILE_READ_ATTRIBUTES))?,
    )
}

/// Cria um arquivo novo (falha se já existe) que também pode ter os atributos lidos.
pub fn cria_novo(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode(GENERIC_WRITE | FILE_READ_ATTRIBUTES | FILE_READ_EA)
        .open(path)
}

/// Abre só para ler a identidade e o estado (o `stat`).
fn abre_identidade(path: &Path) -> io::Result<File> {
    abre(path, FILE_READ_ATTRIBUTES | FILE_READ_EA).or_else(|_| abre(path, FILE_READ_ATTRIBUTES))
}

/// Registra o modo (com o tipo) de um arquivo recém-criado, aberto com `FILE_READ_ATTRIBUTES`.
/// O padrão do Windows (arquivo 0755) não gera registro.
pub fn grava_modo(path: &Path, f: &File, modo: u32) -> io::Result<()> {
    if modo == super::meta::S_IFREG | 0o755 {
        return Ok(());
    }
    let (_, id, criacao) = le_stat(f)?;
    permissoes::define(path, id, criacao, Some(modo), None, None);
    Ok(())
}

/// Como `grava_modo`, e também o dono e o grupo: o arquivo vindo da camada sobreposta.
pub fn grava_atributos(path: &Path, f: &File, modo: u32, uid: u32, gid: u32) -> io::Result<()> {
    let (_, id, criacao) = le_stat(f)?;
    let m = (modo != super::meta::S_IFREG | 0o755).then_some(modo);
    let (u, g) = ((uid != 0).then_some(uid), (gid != 0).then_some(gid));
    if m.is_some() || u.is_some() || g.is_some() {
        permissoes::define(path, id, criacao, m, u, g);
    }
    Ok(())
}

/// chmod: guarda o modo completo (com o tipo, como o WSL).
pub fn muda_modo(path: &Path, perm: u32) -> io::Result<()> {
    let f = abre_identidade(path)?;
    let (atual, id, criacao) = le_stat(&f)?;
    let modo = (atual.mode & super::meta::S_IFMT) | (perm & 0o7777);
    permissoes::define(path, id, criacao, Some(modo), None, None);
    Ok(())
}

/// chown: `u32::MAX` mantém o valor.
pub fn muda_dono(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let f = abre_identidade(path)?;
    let (_, id, criacao) = le_stat(&f)?;
    let novo = |v: u32| (v != u32::MAX).then_some(v);
    permissoes::define(path, id, criacao, None, novo(uid), novo(gid));
    Ok(())
}

/// utimensat: `None` mantém o tempo.
pub fn muda_tempos(path: &Path, atime: Option<Tempo>, mtime: Option<Tempo>) -> io::Result<()> {
    let f = abre(path, FILE_WRITE_ATTRIBUTES)?;
    let mut t = std::fs::FileTimes::new();
    if let Some(a) = atime {
        t = t.set_accessed(a.para_sistema());
    }
    if let Some(m) = mtime {
        t = t.set_modified(m.para_sistema());
    }
    f.set_times(t)
}

/// DeviceIoControl síncrono; devolve os bytes de saída.
fn controle(f: &File, code: u32, entrada: &[u8], saida: &mut [u8]) -> io::Result<usize> {
    let mut n = 0u32;
    // SAFETY: buffers e tamanhos coerentes; chamada síncrona.
    let ok = unsafe {
        DeviceIoControl(
            handle(f),
            code,
            entrada.as_ptr().cast(),
            entrada.len() as u32,
            saida.as_mut_ptr().cast(),
            saida.len() as u32,
            &mut n,
            null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// Cria um link simbólico que aponta para `alvo` (caminho do convidado, guardado como está).
pub fn cria_link(path: &Path, alvo: &str, limite: &Path) -> io::Result<()> {
    if cria_link_nativo(path, alvo, limite)? {
        return Ok(());
    }
    let f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    // REPARSE_DATA_BUFFER: tag, tamanho, reservado; dados LX: versão 2 + alvo em UTF-8.
    let mut buf = Vec::with_capacity(12 + alvo.len());
    buf.extend_from_slice(&TAG_LX_SYMLINK.to_le_bytes());
    buf.extend_from_slice(&((4 + alvo.len()) as u16).to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&2u32.to_le_bytes());
    buf.extend_from_slice(alvo.as_bytes());
    let r = controle(&f, FSCTL_SET_REPARSE_POINT, &buf, &mut []);
    drop(f);
    if let Err(e) = r {
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Texto do alvo (do convidado) como o link nativo do Windows o guarda.
fn para_windows(alvo: &str) -> String {
    alvo.split('/')
        .map(super::nome_host)
        .collect::<Vec<_>>()
        .join("\\")
}

fn do_windows(alvo: &str) -> String {
    alvo.split('\\')
        .map(super::nome_do_host)
        .collect::<Vec<_>>()
        .join("/")
}

/// Tenta o link nativo. `Ok(false)` quer dizer "na dúvida, não": o chamador usa o formato LX.
/// `limite` é a pasta que o convidado enxerga como raiz (ou o volume), de onde o alvo não sai.
fn cria_link_nativo(path: &Path, alvo: &str, limite: &Path) -> io::Result<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateSymbolicLinkW, SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
        SYMBOLIC_LINK_FLAG_DIRECTORY,
    };
    if alvo.is_empty() || alvo.starts_with('/') || do_windows(&para_windows(alvo)) != alvo {
        return Ok(false);
    }
    let Some(pai) = path.parent() else {
        return Ok(false);
    };
    let win = para_windows(alvo);
    let destino = pai.join(&win);
    let (Ok(real), Ok(pai_real), Ok(lim)) = (
        std::fs::canonicalize(&destino),
        std::fs::canonicalize(pai),
        std::fs::canonicalize(limite),
    ) else {
        return Ok(false);
    };
    // O Windows resolve o alvo no ato da criação; fora do volume ou da raiz fica o formato LX.
    if !real.starts_with(&lim) || real.components().next() != pai_real.components().next() {
        return Ok(false);
    }
    let dir = real.is_dir();
    let mut link: Vec<u16> = path.as_os_str().encode_wide().collect();
    link.push(0);
    let mut alvo_w: Vec<u16> = std::ffi::OsStr::new(&win).encode_wide().collect();
    alvo_w.push(0);
    let flags = SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE
        | if dir { SYMBOLIC_LINK_FLAG_DIRECTORY } else { 0 };
    // SAFETY: as duas cadeias são UTF-16 terminadas em zero.
    if unsafe { CreateSymbolicLinkW(link.as_ptr(), alvo_w.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(true)
}

/// Nome de impressão (o texto) de um link nativo: o `readlink` do Linux.
fn le_link_nativo(buf: &[u8]) -> Option<String> {
    let u16_em = |i: usize| {
        buf.get(i..i + 2)
            .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
    };
    // Cabeçalho de 8 bytes + deslocamentos/tamanhos de 4 campos + flags; o texto vem depois.
    let (so, sl, po, pl) = (u16_em(8)?, u16_em(10)?, u16_em(12)?, u16_em(14)?);
    let base = 20;
    let (off, len) = if pl > 0 { (po, pl) } else { (so, sl) };
    let bytes = buf.get(base + off..base + off + len)?;
    let unidades: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let t = String::from_utf16_lossy(&unidades);
    Some(do_windows(t.strip_prefix(r"\??\").unwrap_or(&t)))
}

fn le_link_handle(f: &File) -> io::Result<String> {
    let mut buf = vec![0u8; 16 << 10];
    let n = controle(f, FSCTL_GET_REPARSE_POINT, &[], &mut buf)?;
    if n >= 20 && buf[0..4] == TAG_SYMLINK.to_le_bytes() {
        return le_link_nativo(&buf[..n]).ok_or_else(|| io::ErrorKind::InvalidData.into());
    }
    if n < 12 || buf[0..4] != TAG_LX_SYMLINK.to_le_bytes() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let len = usize::from(u16::from_le_bytes([buf[4], buf[5]]));
    let fim = (8 + len).min(n);
    Ok(String::from_utf8_lossy(&buf[12..fim]).into_owned())
}

/// Alvo de um link simbólico; erro se `path` não for um.
pub fn le_link(path: &Path) -> io::Result<String> {
    le_link_handle(&abre(path, FILE_READ_ATTRIBUTES)?)
}

/// Zera [off, off+n) devolvendo os blocos ao disco. Falha em arquivo mapeado.
pub fn fura(path: &Path, off: u64, n: u64) -> io::Result<()> {
    fura_aberto(&abre(path, GENERIC_READ | GENERIC_WRITE)?, off, n)
}

/// Como `fura`, num handle já aberto com escrita.
pub fn fura_aberto(f: &File, off: u64, n: u64) -> io::Result<()> {
    controle(f, FSCTL_SET_SPARSE, &[], &mut [])?;
    let mut faixa = [0u8; 16];
    faixa[0..8].copy_from_slice(&off.to_le_bytes());
    faixa[8..16].copy_from_slice(&(off + n).to_le_bytes());
    controle(f, FSCTL_SET_ZERO_DATA, &faixa, &mut []).map(|_| ())
}
