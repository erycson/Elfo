//! Os outros processos do Elfo que mapeiam arquivos do disco. O NTFS não corta um arquivo com view
//! mapeada em qualquer processo, e o Linux corta: quem vai cortar pede aos outros que tirem as
//! views, corta, e eles as repõem.

use crate::section;
use crate::trace;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Memory::PAGE_READWRITE;
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    ReleaseMutex, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

const VAGAS: usize = 1024;
/// Quanto se espera um vizinho soltar as views (um processo parado por SIGSTOP não responde).
const PRAZO_MS: u32 = 2000;

#[repr(C)]
struct Quadro {
    /// Quem está cortando agora (só ele escreve, com a vez).
    pedinte: AtomicU32,
    pids: [AtomicU32; VAGAS],
}

struct Mural {
    quadro: *const Quadro,
    /// Um corte por vez, entre todos os processos.
    vez: HANDLE,
}

// SAFETY: memória compartilhada só com atômicos; o handle vale para o processo.
unsafe impl Send for Mural {}
unsafe impl Sync for Mural {}

fn mural() -> Option<&'static Mural> {
    static MURAL: OnceLock<Option<Mural>> = OnceLock::new();
    MURAL
        .get_or_init(|| {
            let tam = size_of::<Quadro>() as u64;
            let (secao, vez) = section::com_nome("Local\\elfo-vizinhos-1", tam)?;
            let view = section::map(&secao, 0, tam, PAGE_READWRITE, None).ok()?;
            // O nome só existe enquanto houver handle aberto: este fica até o processo acabar.
            std::mem::forget(secao);
            Some(Mural {
                quadro: view.base as *const Quadro,
                vez,
            })
        })
        .as_ref()
}

impl Mural {
    fn quadro(&self) -> &Quadro {
        // SAFETY: view do tamanho do quadro, mapeada enquanto o processo viver.
        unsafe { &*self.quadro }
    }
}

/// Evento de `pid`, criado por quem chegar primeiro.
struct Evento(HANDLE);

// SAFETY: handle de objeto do kernel, usável de qualquer thread.
unsafe impl Send for Evento {}

impl Evento {
    fn de(pid: u32, qual: &str) -> Evento {
        let nome: Vec<u16> = format!("Local\\elfo-solta-{pid}-{qual}")
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: nome terminado em zero; auto-reset, não sinalizado.
        Evento(unsafe { CreateEventW(std::ptr::null(), 0, 0, nome.as_ptr()) })
    }

    fn sinaliza(&self) {
        // SAFETY: evento próprio.
        unsafe { SetEvent(self.0) };
    }
}

impl Drop for Evento {
    fn drop(&mut self) {
        // SAFETY: aberto em `de`.
        unsafe { CloseHandle(self.0) };
    }
}

fn abre_processo(pid: u32) -> Option<HANDLE> {
    // SAFETY: só para esperar o fim dele.
    let h = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
    (!h.is_null()).then_some(h)
}

/// Espera o evento ou o fim do processo. `true` = o evento.
fn espera(e: &Evento, processo: HANDLE, ms: u32) -> bool {
    let dois = [e.0, processo];
    // SAFETY: dois handles abertos.
    unsafe { WaitForMultipleObjects(2, dois.as_ptr(), 0, ms) == WAIT_OBJECT_0 }
}

fn vivo(pid: u32) -> bool {
    abre_processo(pid).is_some_and(|h| {
        // SAFETY: handle aberto acima, fechado aqui.
        unsafe {
            let vivo = WaitForSingleObject(h, 0) != WAIT_OBJECT_0;
            CloseHandle(h);
            vivo
        }
    })
}

static ANUNCIADO: AtomicU32 = AtomicU32::new(0);

/// Este processo vai mapear arquivo do disco: entra no mural e passa a atender pedidos.
pub fn anuncia() {
    let eu = std::process::id();
    if ANUNCIADO.swap(eu, SeqCst) == eu {
        return;
    }
    let Some(m) = mural() else { return };
    let pids = &m.quadro().pids;
    let entrou = pids.iter().any(|v| {
        let p = v.load(SeqCst);
        (p == 0 || p == eu || !vivo(p)) && v.compare_exchange(p, eu, SeqCst, SeqCst).is_ok()
    });
    // Os eventos existem antes de a thread: um pedido feito já não se perde.
    let (pede, solto, volta) = (
        Evento::de(eu, "pede"),
        Evento::de(eu, "solto"),
        Evento::de(eu, "volta"),
    );
    if entrou {
        let r = std::thread::Builder::new()
            .stack_size(128 << 10)
            .spawn(move || atende(m, &pede, &solto, &volta));
        if r.is_err() {
            trace!("sem thread para atender pedidos de outros processos");
        }
    }
}

/// No filho do fork a thread não existe.
pub fn no_filho() {
    if ANUNCIADO.load(SeqCst) != 0 {
        anuncia();
    }
}

fn atende(m: &Mural, pede: &Evento, solto: &Evento, volta: &Evento) {
    loop {
        // SAFETY: evento próprio.
        if unsafe { WaitForSingleObject(pede.0, INFINITE) } != WAIT_OBJECT_0 {
            return;
        }
        let Some(quem) = abre_processo(m.quadro().pedinte.load(SeqCst)) else {
            continue;
        };
        {
            let _p = crate::threads::porta_host();
            crate::mm::empresta(|| {
                solto.sinaliza();
                espera(volta, quem, INFINITE);
            });
        }
        // Segunda vez: as views estão de volta, e já se pode cortar de novo.
        solto.sinaliza();
        // SAFETY: aberto acima.
        unsafe { CloseHandle(quem) };
    }
}

/// A vez de cortar. Tomada antes da trava de memória.
pub struct Vez(Option<&'static Mural>);

pub fn vez() -> Vez {
    let m = mural();
    if let Some(m) = m {
        // SAFETY: mutex do mural; abandonado também passa a ser nosso.
        unsafe { WaitForSingleObject(m.vez, INFINITE) };
    }
    Vez(m)
}

impl Drop for Vez {
    fn drop(&mut self) {
        if let Some(m) = self.0 {
            // SAFETY: tomado em `vez`.
            unsafe { ReleaseMutex(m.vez) };
        }
    }
}

/// Vizinhos sem as views; no drop, eles as repõem, e só então o drop volta.
pub struct Soltos(Vec<Vizinho>);

struct Vizinho {
    solto: Evento,
    volta: Evento,
    processo: HANDLE,
}

impl Drop for Soltos {
    fn drop(&mut self) {
        self.0.iter().for_each(|v| v.volta.sinaliza());
        for v in &self.0 {
            espera(&v.solto, v.processo, PRAZO_MS);
            // SAFETY: aberto em `pede`.
            unsafe { CloseHandle(v.processo) };
        }
    }
}

impl Vez {
    /// Pede a todos os outros que soltem as views e espera.
    pub fn pede(&self) -> Soltos {
        let mut soltos = Soltos(Vec::new());
        let Some(m) = self.0 else { return soltos };
        let eu = std::process::id();
        m.quadro().pedinte.store(eu, SeqCst);
        for v in &m.quadro().pids {
            let p = v.load(SeqCst);
            if p == 0 || p == eu {
                continue;
            }
            let Some(processo) = abre_processo(p) else {
                continue;
            };
            let solto = Evento::de(p, "solto");
            // SAFETY: evento próprio.
            unsafe { ResetEvent(solto.0) };
            Evento::de(p, "pede").sinaliza();
            soltos.0.push(Vizinho {
                solto,
                volta: Evento::de(p, "volta"),
                processo,
            });
        }
        for v in &soltos.0 {
            espera(&v.solto, v.processo, PRAZO_MS);
        }
        soltos
    }
}
