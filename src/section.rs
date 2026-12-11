//! Seções do NT (NtCreateSection, NtMapViewOfSection, NtUnmapViewOfSection): mapeamento nativo
//! de arquivo do disco e de memória de paginação (temp FS). Chamadas NT diretas, sem a camada
//! Win32. Status NT é traduzido para errno do Linux em `errno_of`.

use crate::sys::errno::{EACCES, EBADF, EINVAL, EIO, ENOMEM};
use std::ffi::c_void;
use std::ptr::null_mut;
use windows_sys::Wdk::Foundation::NtClose;
use windows_sys::Wdk::Storage::FileSystem::{NtCreateSection, NtFlushVirtualMemory};
use windows_sys::Wdk::System::Memory::{NtMapViewOfSection, NtUnmapViewOfSection};
use windows_sys::Win32::Foundation::{HANDLE, NTSTATUS};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Memory::{
    PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, SEC_COMMIT, SECTION_ALL_ACCESS,
};

/// SECTION_INHERIT: a view não é herdada por processos filhos (ViewShare).
const VIEW_SHARE: i32 = 1;

/// Granularidade de alocação do Windows: o deslocamento de uma view tem de ser múltiplo disso.
pub const GRAN: u64 = 0x10000;

/// Pseudo-handle do processo atual para as chamadas NT (-1).
const CURRENT_PROCESS: HANDLE = -1isize as HANDLE;

/// Status NT (valor negativo = erro) para errno do Linux. Status fora da lista vira EIO.
pub fn errno_of(st: NTSTATUS) -> i64 {
    match st as u32 {
        0xC000_0017 | 0xC000_012D | 0xC000_0018 => -ENOMEM, // NO_MEMORY, COMMITMENT_LIMIT, CONFLICTING_ADDRESSES
        0xC000_000D => -EINVAL,                             // INVALID_PARAMETER
        0xC000_0022 => -EACCES,                             // ACCESS_DENIED
        0xC000_0008 => -EBADF,                              // INVALID_HANDLE
        0xC000_0046 => -EINVAL, // SECTION_TOO_SMALL: mapeamento além do tamanho da seção
        _ => -EIO,
    }
}

fn check(st: NTSTATUS) -> Result<(), i64> {
    if st >= 0 { Ok(()) } else { Err(errno_of(st)) }
}

/// Handle de seção; fecha no drop. Views mapeadas continuam válidas depois do fechamento.
pub struct Section(HANDLE);

// SAFETY: handle de objeto do kernel, usável de qualquer thread.
unsafe impl Send for Section {}
unsafe impl Sync for Section {}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: handle criado por `create_*` e ainda não fechado.
        unsafe { NtClose(self.0) };
    }
}

/// Seção sobre arquivo do disco, com tamanho igual ao do arquivo (sem aumentar o arquivo).
/// `file` precisa ter acesso de leitura (e de escrita se `prot` for PAGE_READWRITE).
pub fn create_for_file(file: HANDLE, prot: u32) -> Result<Section, i64> {
    let mut h: HANDLE = null_mut();
    // SAFETY: ponteiros válidos; MaximumSize nulo usa o tamanho atual do arquivo.
    let st = unsafe {
        NtCreateSection(
            &mut h,
            SECTION_ALL_ACCESS,
            std::ptr::null(),
            std::ptr::null(),
            prot,
            SEC_COMMIT,
            file,
        )
    };
    check(st).map(|()| Section(h))
}

/// Seção de memória de paginação de `size` bytes (temp FS). O conteúdo some quando a última
/// referência fecha.
pub fn create_anon(size: u64) -> Result<Section, i64> {
    let max = size as i64;
    let mut h: HANDLE = null_mut();
    // SAFETY: ponteiros válidos; sem arquivo de origem, a seção fica na paginação.
    let st = unsafe {
        NtCreateSection(
            &mut h,
            SECTION_ALL_ACCESS,
            std::ptr::null(),
            &max,
            PAGE_READWRITE,
            SEC_COMMIT,
            null_mut(),
        )
    };
    check(st).map(|()| Section(h))
}

/// View mapeada de uma seção. `user` é o endereço que o convidado recebe (base + deslocamento
/// dentro da granularidade). `size` é o tamanho real da view mapeada.
pub struct View {
    pub base: u64,
    pub user: u64,
}

/// Mapeia `len` bytes da seção a partir de `off` (qualquer alinhamento de página).
/// `at` pede um endereço fixo (usado para remapear no mesmo lugar depois de um crescimento).
pub fn map(sec: &Section, off: u64, len: u64, prot: u32, at: Option<u64>) -> Result<View, i64> {
    let aligned = off & !(GRAN - 1);
    let delta = off - aligned;
    let size = len + delta;
    let mut base: *mut c_void = at.map_or(null_mut(), |a| (a - delta) as *mut c_void);
    let mut sec_off = aligned as i64;
    let mut vsize = size as usize;
    // SAFETY: ponteiros válidos; o kernel valida endereço, proteção e intervalo.
    let st = unsafe {
        NtMapViewOfSection(
            sec.0,
            CURRENT_PROCESS,
            &mut base,
            0,
            0,
            &mut sec_off,
            &mut vsize,
            VIEW_SHARE,
            0,
            prot,
        )
    };
    check(st)?;
    let base = base as u64;
    Ok(View {
        base,
        user: base + delta,
    })
}

/// Desfaz uma view mapeada por `map`.
pub fn unmap(base: u64) {
    // SAFETY: `base` veio de `map`; desfazer uma view já desfeita falha sem efeito.
    unsafe { NtUnmapViewOfSection(CURRENT_PROCESS, base as *const c_void) };
}

/// Escreve de volta ao arquivo o intervalo [addr, addr+len) de uma view (msync).
pub fn flush(addr: u64, len: u64) -> Result<(), i64> {
    let mut a = addr as *mut c_void;
    let mut l = len as usize;
    let mut iosb: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: ponteiros válidos; o kernel valida o intervalo.
    let st = unsafe { NtFlushVirtualMemory(CURRENT_PROCESS, &mut a, &mut l, &mut iosb) };
    check(st)
}

/// Proteção de seção e de view para um mapeamento de arquivo.
/// Privado usa copy-on-write (PAGE_WRITECOPY); compartilhado usa leitura/escrita direta.
pub fn file_prot(shared: bool, writable: bool) -> u32 {
    if !shared {
        PAGE_WRITECOPY
    } else if writable {
        PAGE_READWRITE
    } else {
        PAGE_READONLY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;

    #[test]
    fn duas_views_da_mesma_secao_compartilham_a_memoria() {
        let sec = create_anon(4096).expect("seção anônima");
        let a = map(&sec, 0, 4096, PAGE_READWRITE, None).expect("view A");
        let b = map(&sec, 0, 4096, PAGE_READWRITE, None).expect("view B");
        // SAFETY: views de 4096 bytes mapeadas acima e ainda vivas.
        unsafe {
            *(a.user as *mut u8) = 42;
            assert_eq!(*(b.user as *const u8), 42);
        }
        unmap(a.base);
        unmap(b.base);
    }

    #[test]
    fn view_de_arquivo_ve_escrita_feita_pelo_handle() {
        let dir = std::env::temp_dir().join(format!("elfo_sec_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v.bin");
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            f.write_all(&[0u8; 8192]).unwrap();
        }
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let sec = create_for_file(f.as_raw_handle() as HANDLE, file_prot(true, true))
            .expect("seção do arquivo");
        let v = map(&sec, 4096, 4096, file_prot(true, true), None).expect("view");
        {
            use std::os::windows::fs::FileExt;
            f.seek_write(b"oi", 4096).unwrap();
        }
        // SAFETY: view de 4096 bytes viva.
        let lido = unsafe { std::slice::from_raw_parts(v.user as *const u8, 2) }.to_vec();
        assert_eq!(lido, b"oi");
        unmap(v.base);
        drop(sec);
        drop(f);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// O NT só põe view em endereço múltiplo de 64 KB. Esta é a restrição que impede view para
    /// segmento ELF cujo endereço e deslocamento no arquivo não batem módulo 64 KB (ver DEGRAUS.md).
    #[test]
    fn view_exige_enderecamento_de_64k() {
        let sec = create_anon(0x20000).expect("seção anônima");
        let a = map(&sec, 0, 0x10000, PAGE_READWRITE, None).expect("view de teste");
        let base = a.base;
        unmap(base);
        let alinhado = map(&sec, 0, 0x1000, PAGE_READWRITE, Some(base)).expect("64K alinhado");
        unmap(alinhado.base);
        assert!(
            map(&sec, 0, 0x1000, PAGE_READWRITE, Some(base + 0x1000)).is_err(),
            "view em endereço só alinhado a 4 KB deveria falhar"
        );
    }
}
