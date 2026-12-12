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

const SLOTS: usize = 1024;
/// Quanto se espera um vizinho soltar as views (um processo parado por SIGSTOP não responde).
const DEADLINE_MS: u32 = 2000;

#[repr(C)]
struct Frame {
    /// Quem está cortando agora (só ele escreve, com a vez).
    requester: AtomicU32,
    pids: [AtomicU32; SLOTS],
}

struct Board {
    frame: *const Frame,
    /// Um corte por vez, entre todos os processos.
    time: HANDLE,
}

// SAFETY: memória compartilhada só com atômicos; o handle vale para o processo.
unsafe impl Send for Board {}
unsafe impl Sync for Board {}

fn board() -> Option<&'static Board> {
    static BOARD: OnceLock<Option<Board>> = OnceLock::new();
    BOARD
        .get_or_init(|| {
            let size = size_of::<Frame>() as u64;
            let (section, time) = section::with_name("Local\\elfo-vizinhos-1", size)?;
            let view = section::map(&section, 0, size, PAGE_READWRITE, None).ok()?;
            // O nome só existe enquanto houver handle aberto: este fica até o processo acabar.
            std::mem::forget(section);
            Some(Board {
                frame: view.base as *const Frame,
                time,
            })
        })
        .as_ref()
}

impl Board {
    fn frame(&self) -> &Frame {
        // SAFETY: view do tamanho do quadro, mapeada enquanto o processo viver.
        unsafe { &*self.frame }
    }
}

/// Evento de `pid`, criado por quem chegar primeiro.
struct Event(HANDLE);

// SAFETY: handle de objeto do kernel, usável de qualquer thread.
unsafe impl Send for Event {}

impl Event {
    fn from(pid: u32, which: &str) -> Event {
        let name: Vec<u16> = format!("Local\\elfo-solta-{pid}-{which}")
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: nome terminado em zero; auto-reset, não sinalizado.
        Event(unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) })
    }

    fn send_signal(&self) {
        // SAFETY: evento próprio.
        unsafe { SetEvent(self.0) };
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: aberto em `from`.
        unsafe { CloseHandle(self.0) };
    }
}

fn open_process(pid: u32) -> Option<HANDLE> {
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
fn wait(e: &Event, process: HANDLE, ms: u32) -> bool {
    let two = [e.0, process];
    // SAFETY: dois handles abertos.
    unsafe { WaitForMultipleObjects(2, two.as_ptr(), 0, ms) == WAIT_OBJECT_0 }
}

fn alive(pid: u32) -> bool {
    open_process(pid).is_some_and(|h| {
        // SAFETY: handle aberto acima, fechado aqui.
        unsafe {
            let alive = WaitForSingleObject(h, 0) != WAIT_OBJECT_0;
            CloseHandle(h);
            alive
        }
    })
}

static ANNOUNCED: AtomicU32 = AtomicU32::new(0);

/// Este processo vai mapear arquivo do disco: entra no mural e passa a atender pedidos.
pub fn announce() {
    let self_pid = std::process::id();
    if ANNOUNCED.swap(self_pid, SeqCst) == self_pid {
        return;
    }
    let Some(m) = board() else { return };
    let pids = &m.frame().pids;
    let entered = pids.iter().any(|v| {
        let p = v.load(SeqCst);
        (p == 0 || p == self_pid || !alive(p))
            && v.compare_exchange(p, self_pid, SeqCst, SeqCst).is_ok()
    });
    // Os eventos existem antes de a thread: um pedido feito já não se perde.
    let (ask, loose, back) = (
        Event::from(self_pid, "pede"),
        Event::from(self_pid, "solto"),
        Event::from(self_pid, "volta"),
    );
    if entered {
        let r = std::thread::Builder::new()
            .stack_size(128 << 10)
            .spawn(move || handle_request(m, &ask, &loose, &back));
        if r.is_err() {
            trace!("sem thread para atender pedidos de outros processos");
        }
    }
}

/// No filho do fork a thread não existe.
pub fn in_child() {
    if ANNOUNCED.load(SeqCst) != 0 {
        announce();
    }
}

fn handle_request(m: &Board, ask: &Event, loose: &Event, back: &Event) {
    loop {
        // SAFETY: evento próprio.
        if unsafe { WaitForSingleObject(ask.0, INFINITE) } != WAIT_OBJECT_0 {
            return;
        }
        let Some(who) = open_process(m.frame().requester.load(SeqCst)) else {
            continue;
        };
        {
            let _p = crate::threads::port_host();
            crate::mm::lend(|| {
                loose.send_signal();
                wait(back, who, INFINITE);
            });
        }
        // Segunda vez: as views estão de volta, e já se pode cortar de novo.
        loose.send_signal();
        // SAFETY: aberto acima.
        unsafe { CloseHandle(who) };
    }
}

/// A vez de cortar. Tomada antes da trava de memória.
pub struct Time(Option<&'static Board>);

pub fn time() -> Time {
    let m = board();
    if let Some(m) = m {
        // SAFETY: mutex do mural; abandonado também passa a ser nosso.
        unsafe { WaitForSingleObject(m.time, INFINITE) };
    }
    Time(m)
}

impl Drop for Time {
    fn drop(&mut self) {
        if let Some(m) = self.0 {
            // SAFETY: tomado em `time`.
            unsafe { ReleaseMutex(m.time) };
        }
    }
}

/// Vizinhos sem as views; no drop, eles as repõem, e só então o drop volta.
pub struct Loose(Vec<Neighbor>);

struct Neighbor {
    loose: Event,
    back: Event,
    process: HANDLE,
}

impl Drop for Loose {
    fn drop(&mut self) {
        self.0.iter().for_each(|v| v.back.send_signal());
        for v in &self.0 {
            wait(&v.loose, v.process, DEADLINE_MS);
            // SAFETY: aberto em `ask`.
            unsafe { CloseHandle(v.process) };
        }
    }
}

impl Time {
    /// Pede a todos os outros que soltem as views e espera.
    pub fn ask(&self) -> Loose {
        let mut loose_list = Loose(Vec::new());
        let Some(m) = self.0 else { return loose_list };
        let self_pid = std::process::id();
        m.frame().requester.store(self_pid, SeqCst);
        for v in &m.frame().pids {
            let p = v.load(SeqCst);
            if p == 0 || p == self_pid {
                continue;
            }
            let Some(process) = open_process(p) else {
                continue;
            };
            let loose = Event::from(p, "solto");
            // SAFETY: evento próprio.
            unsafe { ResetEvent(loose.0) };
            Event::from(p, "pede").send_signal();
            loose_list.0.push(Neighbor {
                loose,
                back: Event::from(p, "volta"),
                process,
            });
        }
        for v in &loose_list.0 {
            wait(&v.loose, v.process, DEADLINE_MS);
        }
        loose_list
    }
}
