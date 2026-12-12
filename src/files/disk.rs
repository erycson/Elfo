//! Metadados e operações de arquivo do disco pelo NTDLL. Links simbólicos relativos, dentro do
//! mesmo volume e com alvo existente, viram links nativos do Windows (o `readlink` devolve o
//! texto do Linux); sem permissão do Windows para isso o convidado recebe `EPERM`. Os demais
//! (absolutos, alvo ainda inexistente, volume diferente) usam o reparse `LX_SYMLINK` do WSL, que
//! o NTFS guarda sem exigir privilégio. Permissões e dono ficam na
//! tabela virtual (`permissions`); os EA do WSL (`$LXMOD`, `$LXUID`, `$LXGID`) só são lidos,
//! para arquivos que já os tinham.

use super::meta::{Stat, Time};
use super::permissions;
use crate::hostfs::Open as OpenOptions;
use std::ffi::c_void;
use std::fs::File;
use std::io;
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
const EPOCH: i64 = 116_444_736_000_000_000;

#[repr(C)]
#[derive(Default)]
struct StatLx {
    file_id: i64,
    creation: i64,
    access: i64,
    write: i64,
    change: i64,
    allocated: i64,
    size: i64,
    attributes: u32,
    tag: u32,
    links: u32,
    access_effective: u32,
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
fn open(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(path)
}

fn time(t: i64) -> Time {
    let d = (t - EPOCH).max(0);
    Time {
        seg: d / 10_000_000,
        nano: (d % 10_000_000) * 100,
    }
}

/// `stat` de um arquivo já aberto, numa só consulta ao kernel.
pub fn stat_handle(f: &File) -> io::Result<Stat> {
    read_stat(f).map(|(s, _, _)| s)
}

/// O `stat` com a identidade do NTFS (`FileId` e data de criação) que chaveia as permissões.
fn read_stat(f: &File) -> io::Result<(Stat, u64, i64)> {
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
    let link = s.attributes & ATTR_REPARSE != 0 && matches!(s.tag, TAG_LX_SYMLINK | TAG_SYMLINK);
    let dir = !link && s.attributes & ATTR_DIRECTORY != 0;
    let (kind, perm) = if link {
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
    let reg = super::permissions::query(s.file_id as u64, s.creation);
    let (kind, perm) = match reg.filter(|r| r.has(permissions::HAS_MODE)) {
        Some(r) => {
            let t = r.mode & super::meta::S_IFMT;
            let special = matches!(t, 0o140000 | 0o010000) && !link && !dir;
            (if special { t } else { kind }, r.mode & 0o7777)
        }
        None => (kind, perm),
    };
    let size = if link {
        read_link_handle(f).map_or(0, |t| t.len() as u64)
    } else if dir {
        4096
    } else {
        s.size as u64
    };
    let uid = match reg.filter(|r| r.has(permissions::HAS_UID)) {
        Some(r) => r.uid,
        None if s.lx_flags & LX_HAS_UID != 0 => s.uid,
        None => 0,
    };
    let gid = match reg.filter(|r| r.has(permissions::HAS_GID)) {
        Some(r) => r.gid,
        None if s.lx_flags & LX_HAS_GID != 0 => s.gid,
        None => 0,
    };
    let st = Stat {
        dev: 1,
        mode: kind | perm,
        nlink: u64::from(s.links.max(1)),
        uid,
        gid,
        size,
        ino: (s.file_id as u64) | 1,
        rdev: 0,
        blocks: if dir {
            8
        } else {
            (s.allocated as u64).div_ceil(512)
        },
        atime: time(s.access),
        mtime: time(s.write),
        ctime: time(s.change),
    };
    Ok((st, s.file_id as u64, s.creation))
}

/// `lstat` de um caminho do host.
pub fn stat(path: &Path) -> io::Result<Stat> {
    stat_handle(
        &open(path, FILE_READ_ATTRIBUTES | FILE_READ_EA)
            .or_else(|_| open(path, FILE_READ_ATTRIBUTES))?,
    )
}

/// Cria um arquivo novo (falha se já existe) que também pode ter os atributos lidos.
pub fn create_new(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode(GENERIC_WRITE | FILE_READ_ATTRIBUTES | FILE_READ_EA)
        .open(path)
}

/// Abre só para ler a identidade e o estado (o `stat`).
fn open_identity(path: &Path) -> io::Result<File> {
    open(path, FILE_READ_ATTRIBUTES | FILE_READ_EA).or_else(|_| open(path, FILE_READ_ATTRIBUTES))
}

/// Registra o modo (com o tipo) de um arquivo recém-criado, aberto com `FILE_READ_ATTRIBUTES`.
/// O padrão do Windows (arquivo 0755) não gera registro.
pub fn write_mode(path: &Path, f: &File, mode: u32) -> io::Result<()> {
    if mode == super::meta::S_IFREG | 0o755 {
        return Ok(());
    }
    let (_, id, creation) = read_stat(f)?;
    permissions::define(path, id, creation, Some(mode), None, None);
    Ok(())
}

/// Como `write_mode`, e também o dono e o grupo: o arquivo vindo da camada sobreposta.
pub fn write_attributes(path: &Path, f: &File, mode: u32, uid: u32, gid: u32) -> io::Result<()> {
    let (_, id, creation) = read_stat(f)?;
    let m = (mode != super::meta::S_IFREG | 0o755).then_some(mode);
    let (u, g) = ((uid != 0).then_some(uid), (gid != 0).then_some(gid));
    if m.is_some() || u.is_some() || g.is_some() {
        permissions::define(path, id, creation, m, u, g);
    }
    Ok(())
}

/// chmod: guarda o modo completo (com o tipo, como o WSL).
pub fn change_mode(path: &Path, perm: u32) -> io::Result<()> {
    let f = open_identity(path)?;
    let (current, id, creation) = read_stat(&f)?;
    let mode = (current.mode & super::meta::S_IFMT) | (perm & 0o7777);
    permissions::define(path, id, creation, Some(mode), None, None);
    Ok(())
}

/// chown: `u32::MAX` mantém o valor.
pub fn change_owner(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let f = open_identity(path)?;
    let (_, id, creation) = read_stat(&f)?;
    let new = |v: u32| (v != u32::MAX).then_some(v);
    permissions::define(path, id, creation, None, new(uid), new(gid));
    Ok(())
}

/// utimensat: `None` mantém o tempo.
pub fn change_times(path: &Path, atime: Option<Time>, mtime: Option<Time>) -> io::Result<()> {
    let f = open(path, FILE_WRITE_ATTRIBUTES)?;
    let mut t = std::fs::FileTimes::new();
    if let Some(a) = atime {
        t = t.set_accessed(a.for_system());
    }
    if let Some(m) = mtime {
        t = t.set_modified(m.for_system());
    }
    f.set_times(t)
}

/// DeviceIoControl síncrono; devolve os bytes de saída.
fn control(f: &File, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
    let mut n = 0u32;
    // SAFETY: buffers e tamanhos coerentes; chamada síncrona.
    let ok = unsafe {
        DeviceIoControl(
            handle(f),
            code,
            input.as_ptr().cast(),
            input.len() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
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

/// Cria um link simbólico que aponta para `target` (caminho do convidado, guardado como está).
pub fn create_link(path: &Path, target: &str, limit: &Path) -> io::Result<()> {
    if create_link_native(path, target, limit)? {
        return Ok(());
    }
    let f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    // REPARSE_DATA_BUFFER: tag, tamanho, reservado; dados LX: versão 2 + alvo em UTF-8.
    let mut buf = Vec::with_capacity(12 + target.len());
    buf.extend_from_slice(&TAG_LX_SYMLINK.to_le_bytes());
    buf.extend_from_slice(&((4 + target.len()) as u16).to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&2u32.to_le_bytes());
    buf.extend_from_slice(target.as_bytes());
    let r = control(&f, FSCTL_SET_REPARSE_POINT, &buf, &mut []);
    drop(f);
    if let Err(e) = r {
        let _ = crate::hostfs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Texto do alvo (do convidado) como o link nativo do Windows o guarda.
fn para_windows(target: &str) -> String {
    target
        .split('/')
        .map(super::name_host)
        .collect::<Vec<_>>()
        .join("\\")
}

fn from_windows(target: &str) -> String {
    target
        .split('\\')
        .map(super::host_name)
        .collect::<Vec<_>>()
        .join("/")
}

/// Tenta o link nativo. `Ok(false)` quer dizer "na dúvida, não": o chamador usa o formato LX.
/// `limit` é a pasta que o convidado enxerga como raiz (ou o volume), de onde o alvo não sai.
fn create_link_native(path: &Path, target: &str, limit: &Path) -> io::Result<bool> {
    if target.is_empty() || target.starts_with('/') || from_windows(&para_windows(target)) != target
    {
        return Ok(false);
    }
    let Some(parent) = path.parent() else {
        return Ok(false);
    };
    let win = para_windows(target);
    let destination = parent.join(&win);
    let (Ok(real), Ok(parent_real), Ok(lim)) = (
        crate::hostfs::canonicalize(&destination),
        crate::hostfs::canonicalize(parent),
        crate::hostfs::canonicalize(limit),
    ) else {
        return Ok(false);
    };
    // O Windows resolve o alvo no ato da criação; fora do volume ou da raiz fica o formato LX.
    if !real.starts_with(&lim) || real.components().next() != parent_real.components().next() {
        return Ok(false);
    }
    crate::hostfs::symlink_native(path, &win, crate::hostfs::is_dir(&real))?;
    Ok(true)
}

/// Nome de impressão (o texto) de um link nativo: o `readlink` do Linux.
fn read_link_native(buf: &[u8]) -> Option<String> {
    let u16_em = |i: usize| {
        buf.get(i..i + 2)
            .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
    };
    // Cabeçalho de 8 bytes + deslocamentos/tamanhos de 4 campos + flags; o texto vem depois.
    let (so, sl, po, pl) = (u16_em(8)?, u16_em(10)?, u16_em(12)?, u16_em(14)?);
    let base = 20;
    let (off, len) = if pl > 0 { (po, pl) } else { (so, sl) };
    let bytes = buf.get(base + off..base + off + len)?;
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let t = String::from_utf16_lossy(&units);
    Some(from_windows(t.strip_prefix(r"\??\").unwrap_or(&t)))
}

fn read_link_handle(f: &File) -> io::Result<String> {
    let mut buf = vec![0u8; 16 << 10];
    let n = control(f, FSCTL_GET_REPARSE_POINT, &[], &mut buf)?;
    if n >= 20 && buf[0..4] == TAG_SYMLINK.to_le_bytes() {
        return read_link_native(&buf[..n]).ok_or_else(|| io::ErrorKind::InvalidData.into());
    }
    if n < 12 || buf[0..4] != TAG_LX_SYMLINK.to_le_bytes() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let len = usize::from(u16::from_le_bytes([buf[4], buf[5]]));
    let end = (8 + len).min(n);
    Ok(String::from_utf8_lossy(&buf[12..end]).into_owned())
}

/// Alvo de um link simbólico; erro se `path` não for um.
pub fn read_link(path: &Path) -> io::Result<String> {
    read_link_handle(&open(path, FILE_READ_ATTRIBUTES)?)
}

/// Zera [off, off+n) devolvendo os blocos ao disco. Falha em arquivo mapeado.
pub fn punch(path: &Path, off: u64, n: u64) -> io::Result<()> {
    punch_open(&open(path, GENERIC_READ | GENERIC_WRITE)?, off, n)
}

/// Como `punch`, num handle já aberto com escrita.
pub fn punch_open(f: &File, off: u64, n: u64) -> io::Result<()> {
    control(f, FSCTL_SET_SPARSE, &[], &mut [])?;
    let mut range = [0u8; 16];
    range[0..8].copy_from_slice(&off.to_le_bytes());
    range[8..16].copy_from_slice(&(off + n).to_le_bytes());
    control(f, FSCTL_SET_ZERO_DATA, &range, &mut []).map(|_| ())
}
