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
    MEM_COMMIT, MEM_FREE, MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER,
    MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, MEM_RESET, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS,
    PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, SEC_COMMIT, SEC_RESERVE, SECTION_ALL_ACCESS,
    VirtualProtect, VirtualQuery, VirtualUnlock,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtAllocateVirtualMemory(
        process: HANDLE,
        base: *mut *mut c_void,
        zero_bits: usize,
        size: *mut usize,
        alloc_type: u32,
        protect: u32,
    ) -> NTSTATUS;
    fn NtAllocateVirtualMemoryEx(
        process: HANDLE,
        base: *mut *mut c_void,
        size: *mut usize,
        alloc_type: u32,
        protect: u32,
        params: *mut c_void,
        param_count: u32,
    ) -> NTSTATUS;
    fn NtFreeVirtualMemory(
        process: HANDLE,
        base: *mut *mut c_void,
        size: *mut usize,
        free_type: u32,
    ) -> NTSTATUS;
    fn NtUnmapViewOfSectionEx(process: HANDLE, base: *mut c_void, flags: u32) -> NTSTATUS;
    fn NtMapViewOfSectionEx(
        section: HANDLE,
        process: HANDLE,
        base: *mut *mut c_void,
        offset: *mut i64,
        view_size: *mut usize,
        alloc_type: u32,
        protect: u32,
        params: *mut c_void,
        param_count: u32,
    ) -> NTSTATUS;
}

/// `NtFreeVirtualMemory`: junta placeholders vizinhos (valor do winnt.h).
const MEM_COALESCE_PLACEHOLDERS: u32 = 1;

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
#[cfg(test)]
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

/// Seção de paginação só reservada: `size` bytes de endereço, sem memória cobrada. As páginas
/// passam a existir com `commit` numa view dela, e valem para todas as views da seção.
pub fn create_reserve(size: u64) -> Result<Section, i64> {
    let max = size as i64;
    let mut h: HANDLE = null_mut();
    // SAFETY: ponteiros válidos; sem arquivo de origem.
    let st = unsafe {
        NtCreateSection(
            &mut h,
            SECTION_ALL_ACCESS,
            std::ptr::null(),
            &max,
            PAGE_READWRITE,
            SEC_RESERVE,
            null_mut(),
        )
    };
    check(st).map(|()| Section(h))
}

/// Commit de [addr, addr+len) dentro de uma view de seção reservada. Páginas já commitadas ficam
/// como estão (o conteúdo não muda).
pub fn commit(addr: u64, len: u64) -> Result<(), i64> {
    let mut base = addr as *mut c_void;
    let mut size = len as usize;
    // SAFETY: o kernel valida o intervalo; só atua sobre a view informada.
    let st = unsafe {
        NtAllocateVirtualMemory(
            CURRENT_PROCESS,
            &mut base,
            0,
            &mut size,
            MEM_COMMIT,
            PAGE_READWRITE,
        )
    };
    check(st)
}

/// Aplica `prot` (Win32) em [addr, addr+len), já commitado.
pub fn protege(addr: u64, len: u64, prot: u32) -> Result<(), i64> {
    let mut antes = 0u32;
    // SAFETY: o kernel valida o intervalo; falha sem efeito.
    let ok = unsafe { VirtualProtect(addr as *const c_void, len as usize, prot, &mut antes) };
    if ok == 0 { Err(-ENOMEM) } else { Ok(()) }
}

/// Percorre as regiões de [addr, addr+len): (início, bytes, informação do kernel).
pub fn regioes(
    addr: u64,
    len: u64,
    mut f: impl FnMut(u64, u64, &MEMORY_BASIC_INFORMATION) -> Result<(), i64>,
) -> Result<(), i64> {
    let end = addr + len;
    let mut a = addr;
    while a < end {
        // SAFETY: a estrutura é só de inteiros e ponteiros; zerada é válida como saída.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: ponteiro e tamanho da estrutura de saída corretos.
        let n = unsafe {
            VirtualQuery(
                a as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n == 0 {
            return Err(-ENOMEM);
        }
        let fim = (info.BaseAddress as u64 + info.RegionSize as u64).min(end);
        f(a, fim - a, &info)?;
        a = fim;
    }
    Ok(())
}

/// Avisa que o conteúdo de [addr, addr+len) não interessa mais (`MEM_RESET`): as páginas inteiras
/// do intervalo podem sair da RAM sem ir para o arquivo de paginação.
pub fn descarta(addr: u64, len: u64) {
    let ini = addr.next_multiple_of(4096);
    let fim = (addr + len) & !4095;
    if ini >= fim {
        return;
    }
    let mut base = ini as *mut c_void;
    let mut size = (fim - ini) as usize;
    // SAFETY: intervalo commitado do chamador; MEM_RESET não muda proteção nem commit.
    unsafe {
        NtAllocateVirtualMemory(
            CURRENT_PROCESS,
            &mut base,
            0,
            &mut size,
            MEM_RESET,
            PAGE_READWRITE,
        );
        // Destravar uma página não travada a retira do working set.
        VirtualUnlock(ini as *const c_void, (fim - ini) as usize);
    }
}

/// Mapeia `len` bytes de `sec` no placeholder que começa em `addr` (do mesmo tamanho).
pub fn preenche(addr: u64, sec: &Section, off: u64, len: u64, prot: u32) -> Result<(), i64> {
    let mut base = addr as *mut c_void;
    let mut off = off as i64;
    let mut size = len as usize;
    // SAFETY: `addr` é um placeholder de `len` bytes, substituído pela view.
    let st = unsafe {
        NtMapViewOfSectionEx(
            sec.0,
            CURRENT_PROCESS,
            &mut base,
            &mut off,
            &mut size,
            MEM_REPLACE_PLACEHOLDER,
            prot,
            null_mut(),
            0,
        )
    };
    check(st)
}

/// Desfaz a view em `addr` deixando um placeholder: o endereço continua reservado e o acesso falha.
pub fn esvazia(addr: u64) {
    // SAFETY: `addr` é a base de uma view que substituiu um placeholder.
    unsafe {
        NtUnmapViewOfSectionEx(
            CURRENT_PROCESS,
            addr as *mut c_void,
            MEM_PRESERVE_PLACEHOLDER,
        )
    };
}

/// Libera um placeholder.
pub fn libera(addr: u64) {
    let mut b = addr as *mut c_void;
    let mut l = 0usize;
    // SAFETY: libera o placeholder que começa em `addr`.
    unsafe { NtFreeVirtualMemory(CURRENT_PROCESS, &mut b, &mut l, MEM_RELEASE) };
}

/// Pedaço de uma view contínua: `len` bytes de `sec` a partir de `off`.
pub struct Pedaco<'a> {
    /// `None` deixa o pedaço vazio (placeholder).
    pub sec: Option<&'a Section>,
    pub off: u64,
    pub len: u64,
}

/// Divide o placeholder que começa em `addr`: os primeiros `len` bytes viram um placeholder à
/// parte (`len` múltiplo de 64 KB).
pub fn divide(addr: u64, len: u64) -> Result<(), i64> {
    let mut b = addr as *mut c_void;
    let mut l = len as usize;
    // SAFETY: o kernel valida que [addr, addr+len) está dentro de um placeholder.
    let st = unsafe {
        NtFreeVirtualMemory(
            CURRENT_PROCESS,
            &mut b,
            &mut l,
            MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
        )
    };
    check(st)
}

/// Junta os placeholders vizinhos que formam [addr, addr+len) num só.
pub fn junta(addr: u64, len: u64) -> Result<(), i64> {
    let mut b = addr as *mut c_void;
    let mut l = len as usize;
    // SAFETY: o kernel valida que o intervalo é feito de placeholders inteiros.
    let st = unsafe {
        NtFreeVirtualMemory(
            CURRENT_PROCESS,
            &mut b,
            &mut l,
            MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS,
        )
    };
    check(st)
}

/// Tira [addr, addr+len) de uma reserva privada, deixando o endereço livre. O NT permite soltar
/// um trecho do meio (o `VirtualFree` do Win32, não).
pub fn solta_reserva(addr: u64, len: u64) -> Result<(), i64> {
    regioes(addr, len, |a, n, info| {
        if info.State == MEM_FREE {
            return Ok(());
        }
        let mut b = a as *mut c_void;
        let mut l = n as usize;
        // SAFETY: trecho de uma reserva privada da arena do convidado.
        check(unsafe { NtFreeVirtualMemory(CURRENT_PROCESS, &mut b, &mut l, MEM_RELEASE) })
    })
}

/// Volta a reservar o que estiver livre em [addr, addr+len).
pub fn reserva_de_volta(addr: u64, len: u64) {
    let r = regioes(addr, len, |a, n, info| {
        if info.State != MEM_FREE {
            return Ok(());
        }
        let mut b = a as *mut c_void;
        let mut l = n as usize;
        // SAFETY: reserva sem commit num trecho livre.
        check(unsafe {
            NtAllocateVirtualMemory(
                CURRENT_PROCESS,
                &mut b,
                0,
                &mut l,
                MEM_RESERVE,
                PAGE_NOACCESS,
            )
        })
    });
    if let Err(e) = r {
        eprintln!("[loader] nao consegui devolver 0x{addr:x} a arena (errno {e})");
    }
}

/// Mapeia vários pedaços em endereços consecutivos, como uma faixa só. Todo `off` é múltiplo de
/// 64 KB, e todo `len` também, menos o do último (múltiplo de página).
/// Devolve a base de cada pedaço (a primeira é o início da faixa); cada uma sai com `unmap`.
/// `at` põe a faixa num endereço livre dado (múltiplo de 64 KB).
pub fn map_contiguo(pedacos: &[Pedaco], prot: u32, at: Option<u64>) -> Result<Vec<u64>, i64> {
    let total: u64 = pedacos.iter().map(|p| p.len).sum();
    let mut base: *mut c_void = at.map_or(null_mut(), |a| a as *mut c_void);
    let mut size = total as usize;
    // SAFETY: reserva um placeholder (endereço sem memória) do tamanho da faixa inteira.
    let st = unsafe {
        NtAllocateVirtualMemoryEx(
            CURRENT_PROCESS,
            &mut base,
            &mut size,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            PAGE_NOACCESS,
            null_mut(),
            0,
        )
    };
    check(st)?;
    let inicio = base as u64;
    let mut feitos: Vec<(u64, bool)> = Vec::with_capacity(pedacos.len());
    let mut addr = inicio;
    for (i, p) in pedacos.iter().enumerate() {
        // Separa do restante o placeholder deste pedaço (o último já tem o tamanho certo).
        if i + 1 < pedacos.len()
            && let Err(e) = divide(addr, p.len)
        {
            desfaz(&feitos, addr);
            return Err(e);
        }
        if let Some(sec) = p.sec
            && let Err(e) = preenche(addr, sec, p.off, p.len, prot)
        {
            desfaz(&feitos, addr);
            return Err(e);
        }
        feitos.push((addr, p.sec.is_some()));
        addr += p.len;
    }
    Ok(feitos.into_iter().map(|(b, _)| b).collect())
}

/// Limpa uma montagem que falhou: pedaços já feitos e o placeholder que sobrou em `resto`.
fn desfaz(feitos: &[(u64, bool)], resto: u64) {
    for &(b, mapeado) in feitos {
        if mapeado { unmap(b) } else { libera(b) }
    }
    libera(resto);
}

/// View mapeada de uma seção. `user` é o endereço que o convidado recebe (base + deslocamento
/// dentro da granularidade). `size` é o tamanho real da view mapeada.
pub struct View {
    pub base: u64,
    #[cfg_attr(not(test), allow(dead_code))]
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
        // Entre soltar um endereço e pedi-lo de novo, outro teste do mesmo processo pode ocupá-lo.
        let base = (0..32)
            .find_map(|_| {
                let a = map(&sec, 0, 0x10000, PAGE_READWRITE, None).expect("view de teste");
                unmap(a.base);
                let v = map(&sec, 0, 0x1000, PAGE_READWRITE, Some(a.base)).ok()?;
                unmap(v.base);
                Some(a.base)
            })
            .expect("view em endereço múltiplo de 64 KB");
        assert!(
            map(&sec, 0, 0x1000, PAGE_READWRITE, Some(base + 0x1000)).is_err(),
            "view em endereço só alinhado a 4 KB deveria falhar"
        );
    }
}
