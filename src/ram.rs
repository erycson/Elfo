//! Arquivo em RAM (temp FS). O conteúdo fica numa seção de paginação do NT, então um `mmap`
//! é uma view da mesma seção e enxerga as mesmas páginas que `read`/`write`.
//! Seção não cresce: quando o arquivo passa da capacidade, cria-se uma seção maior, copia-se o
//! conteúdo e `mm::ram_moved` remapeia as views no mesmo endereço (o convidado não vê a troca).
//! Invariante: todo byte em [size, cap) é zero (o encolhimento zera a sobra).
//! Ordem de travas: TABELA de arquivos -> STATE do mm -> este nó. Este nó nunca chama o mm
//! com a própria trava presa.

use crate::mm::{self, PAGE};
use crate::section::{self, Section, View};
use crate::sys::errno::{EINVAL, ENOMEM};
use std::sync::{Arc, Mutex, MutexGuard};
use windows_sys::Win32::System::Memory::PAGE_READWRITE;

struct Data {
    sec: Option<Arc<Section>>,
    /// Tamanho da seção em bytes (múltiplo de página). Crescimento dobra a capacidade.
    cap: u64,
    /// View própria do nó sobre a seção inteira, para `read`/`write` (0 se não há seção).
    view: u64,
    /// Tamanho do arquivo, como o convidado vê (`fstat`, `lseek`).
    len: u64,
}

pub struct RamNode {
    d: Mutex<Data>,
}

fn round_page(v: u64) -> u64 {
    (v + PAGE - 1) & !(PAGE - 1)
}

impl RamNode {
    pub fn new() -> Arc<RamNode> {
        Arc::new(RamNode {
            d: Mutex::new(Data {
                sec: None,
                cap: 0,
                view: 0,
                len: 0,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Data> {
        self.d.lock().expect("mutex de arquivo em RAM envenenado")
    }

    /// Tamanho do arquivo em bytes.
    pub fn size(&self) -> u64 {
        self.lock().len
    }

    /// Copia até `buf.len()` bytes a partir de `off`, limitado ao tamanho do arquivo.
    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> usize {
        let d = self.lock();
        if off >= d.len {
            return 0;
        }
        let n = buf.len().min((d.len - off) as usize);
        // SAFETY: [off, off+n) está em [0, len) ⊂ [0, cap), coberto pela view própria, que
        // continua mapeada enquanto a trava de `d` é mantida.
        unsafe {
            std::ptr::copy_nonoverlapping((d.view + off) as *const u8, buf.as_mut_ptr(), n);
        }
        n
    }

    /// Grava `data` em `off`, estendendo o arquivo se preciso (o buraco fica com zeros).
    pub fn write_at(self: &Arc<Self>, off: u64, data: &[u8]) -> Result<usize, i64> {
        let end = off.checked_add(data.len() as u64).ok_or(-ENOMEM)?;
        let grew = {
            let mut d = self.lock();
            let grew = ensure(&mut d, end)?;
            // SAFETY: [off, end) está em [0, cap) porque `ensure` garantiu cap >= end.
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), (d.view + off) as *mut u8, data.len());
            }
            if end > d.len {
                d.len = end;
            }
            grew
        };
        if grew {
            mm::ram_moved(self);
        }
        Ok(data.len())
    }

    /// Define o tamanho: encolhe (zerando a sobra) ou estende com zeros.
    pub fn set_len(self: &Arc<Self>, new_len: u64) -> Result<(), i64> {
        let grew = {
            let mut d = self.lock();
            let grew = ensure(&mut d, new_len)?;
            if new_len < d.len {
                // SAFETY: [new_len, len) está dentro da capacidade (len <= cap).
                unsafe {
                    std::ptr::write_bytes(
                        (d.view + new_len) as *mut u8,
                        0,
                        (d.len - new_len) as usize,
                    );
                }
            }
            d.len = new_len;
            grew
        };
        if grew {
            mm::ram_moved(self);
        }
        Ok(())
    }

    /// Cria uma view [off, off+len) da seção para um mapeamento do convidado. `at` pede um
    /// endereço fixo (remapeamento depois de crescer ou de partir uma view).
    pub fn map(&self, off: u64, len: u64, prot: u32, at: Option<u64>) -> Result<View, i64> {
        let d = self.lock();
        let sec = d.sec.as_ref().ok_or(-EINVAL)?;
        section::map(sec, off, len, prot, at)
    }
}

/// Garante capacidade para `need` bytes. Devolve true se a seção foi trocada (as views antigas
/// ainda apontam para a seção antiga e precisam ser remapeadas por `mm::ram_moved`).
fn ensure(d: &mut Data, need: u64) -> Result<bool, i64> {
    if need <= d.cap {
        return Ok(false);
    }
    let new_cap = round_page(need).max(d.cap.saturating_mul(2));
    let sec = section::create_anon(new_cap)?;
    let view = section::map(&sec, 0, new_cap, PAGE_READWRITE, None)?;
    if d.len > 0 {
        // SAFETY: o conteúdo antigo [0, len) está na view antiga, ainda mapeada; a nova view
        // tem new_cap >= need > len bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                d.view as *const u8,
                view.user as *mut u8,
                d.len as usize,
            );
        }
    }
    if d.view != 0 {
        section::unmap(d.view);
    }
    d.sec = Some(Arc::new(sec));
    d.cap = new_cap;
    d.view = view.user;
    Ok(true)
}
