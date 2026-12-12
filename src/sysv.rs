//! IPC SysV: memória compartilhada, semáforos e filas de mensagens. O Windows não tem nada
//! disso entre processos, então o registro (chave, id, objeto) e os próprios objetos ficam na
//! memória comum da árvore. A memória compartilhada é um arquivo em RAM mapeado em cada
//! processo; os semáforos e as filas esperam em laço curto, como o FIFO.

use crate::files::fifo;
use crate::mem;
use crate::mm;
use crate::ram::{RamNode, comum};
use crate::sys::errno::*;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const IPC_CREAT: u64 = 0o1000;
const IPC_EXCL: u64 = 0o2000;
const IPC_NOWAIT: u64 = 0o4000;
const IPC_RMID: u64 = 0;
const IPC_SET: u64 = 1;
const IPC_STAT: u64 = 2;
const SHM_RDONLY: u64 = 0o10000;
const SHM_RND: u64 = 0o20000;
const SEM_UNDO: i16 = 0x1000;
const MSG_NOERROR: u64 = 0o10000;
const MSG_EXCEPT: u64 = 0o20000;
const PAGE: u64 = 4096;
/// Limites do Linux (`SEMMSL`, `SEMOPM`, `MSGMAX`, `MSGMNB`, `SHMMNI`).
const SEMMSL: u64 = 32000;
const SEMOPM: u64 = 500;
const MSGMAX: u64 = 8192;
const MSGMNB: u64 = 16384;
const IDS_MAX: usize = 4096;

const SHM: u32 = 0;
const SEM: u32 = 1;
const MSG: u32 = 2;
const MQ: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct Ent {
    tipo: u32,
    id: u32,
    chave: i64,
    /// Endereço do objeto: o arquivo em RAM, os semáforos ou a fila.
    dado: u64,
    /// Tamanho do segmento ou quantidade de semáforos.
    n: u64,
    mode: u32,
    /// Removido com `IPC_RMID`, mas ainda com quem o usa (só a memória compartilhada).
    dest: u32,
    criador: u32,
    ultimo: u32,
    ctime: u64,
    atime: u64,
    dtime: u64,
    /// O espaço de nomes de IPC a que pertence (0 = o do começo).
    ns: u32,
    _p: u32,
}

#[repr(C)]
struct Reg {
    prox: u32,
    /// Último espaço de nomes criado por `unshare`.
    prox_ns: u32,
    ents: comum::Vetor,
    host: Nome,
    dominio: Nome,
}

/// Nome do host ou do domínio; `definido == 0` é o padrão.
#[repr(C)]
#[derive(Clone, Copy)]
struct Nome {
    definido: u32,
    len: u32,
    b: [u8; 65],
}

/// O espaço de nomes de IPC deste processo; o filho herda.
static IPC_NS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Hostname e domínio próprios deste processo, depois de `unshare(CLONE_NEWUTS)`.
static UTS_LOCAL: Mutex<Option<[Nome; 2]>> = Mutex::new(None);

fn ns() -> u32 {
    IPC_NS.load(std::sync::atomic::Ordering::Relaxed)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Sem {
    val: u32,
    pid: u32,
    ncnt: u32,
    zcnt: u32,
}

#[repr(C)]
struct Fila {
    bytes: u64,
    qbytes: u64,
    /// Endereços dos blocos de mensagem, do mais antigo ao mais novo.
    msgs: comum::Vetor,
    stime: u64,
    rtime: u64,
    ctime: u64,
    lspid: u32,
    lrpid: u32,
}

/// Cabeçalho de uma mensagem; o texto vem logo depois.
#[repr(C)]
struct Msg {
    tipo: i64,
    len: u64,
}

fn agora() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn eu() -> u32 {
    std::process::id()
}

fn reg() -> &'static mut Reg {
    let p = comum::raiz_do_sysv();
    // SAFETY: campo do cabeçalho; zero é "ainda não criado". Com a trava tomada.
    unsafe {
        if *p == 0 {
            *p = comum::aloca(size_of::<Reg>()).expect("memoria comum");
        }
        &mut *(*p as *mut Reg)
    }
}

fn ents() -> &'static mut [Ent] {
    // SAFETY: o vetor é de Ent; vale até a próxima inserção ou remoção.
    unsafe { reg().ents.fatia::<Ent>() }
}

fn acha(tipo: u32, id: u64) -> Option<&'static mut Ent> {
    ents()
        .iter_mut()
        .find(|e| e.tipo == tipo && u64::from(e.id) == id && e.ns == ns())
}

fn tira(id: u32, tipo: u32) {
    if let Some(i) = ents().iter().position(|e| e.tipo == tipo && e.id == id) {
        reg().ents.remove::<Ent>(i);
    }
}

/// Memória compartilhada removida que ninguém mais usa vai embora.
fn limpa() {
    let mortos: Vec<(u32, u64)> = ents()
        .iter()
        .filter(|e| e.tipo == SHM && e.dest != 0 && RamNode::donos_externos(e.dado) == 0)
        .map(|e| (e.id, e.dado))
        .collect();
    for (id, no) in mortos {
        tira(id, SHM);
        RamNode::larga_em_voo(no);
    }
}

/// `shmget`, `semget`, `msgget`: acha ou cria o objeto da chave.
fn pega(
    tipo: u32,
    chave: i32,
    flags: u64,
    confere: impl Fn(&Ent) -> Result<(), i64>,
    cria: impl FnOnce() -> Result<(u64, u64), i64>,
) -> i64 {
    let _t = comum::trava();
    limpa();
    if chave != 0 {
        let achou = ents()
            .iter()
            .find(|e| e.tipo == tipo && e.chave == i64::from(chave) && e.dest == 0 && e.ns == ns());
        if let Some(e) = achou {
            if flags & IPC_CREAT != 0 && flags & IPC_EXCL != 0 {
                return -EEXIST;
            }
            return confere(e).map_or_else(|e| e, |()| i64::from(e.id));
        }
        if flags & IPC_CREAT == 0 {
            return -ENOENT;
        }
    }
    if ents().len() >= IDS_MAX {
        return -ENOSPC;
    }
    let (dado, n) = match cria() {
        Ok(v) => v,
        Err(e) => return e,
    };
    let r = reg();
    let id = r.prox;
    r.prox += 1;
    let e = Ent {
        tipo,
        id,
        chave: i64::from(chave),
        dado,
        n,
        mode: (flags & 0o777) as u32,
        dest: 0,
        criador: eu(),
        ultimo: 0,
        ctime: agora(),
        atime: 0,
        dtime: 0,
        ns: ns(),
        _p: 0,
    };
    if r.ents.empurra(e).is_none() {
        return -ENOMEM;
    }
    i64::from(id)
}

/// Escreve o `ipc_perm` (48 bytes) no começo de `p`.
fn perm(p: &mut [u8], e: &Ent) {
    p[0..4].copy_from_slice(&(e.chave as i32).to_le_bytes());
    // uid, gid, cuid e cgid: o convidado é root.
    p[20..24].copy_from_slice(&(e.mode | if e.dest != 0 { 0o1000 } else { 0 }).to_le_bytes());
    p[24..26].copy_from_slice(&(e.id as u16).to_le_bytes());
}

fn escreve_u64(p: &mut [u8], off: usize, v: u64) {
    p[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn escreve_u32(p: &mut [u8], off: usize, v: u32) {
    p[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

// ---- memória compartilhada ----

pub fn shmget(chave: u64, tam: u64, flags: u64) -> i64 {
    pega(
        SHM,
        chave as i32,
        flags,
        |e| if tam > e.n { Err(-EINVAL) } else { Ok(()) },
        || {
            if tam == 0 {
                return Err(-EINVAL);
            }
            let len = tam.div_ceil(PAGE) * PAGE;
            let node = RamNode::new();
            node.set_len(len)?;
            Ok((node.em_voo(), tam))
        },
    )
}

pub fn shmat(id: u64, addr: u64, flags: u64) -> i64 {
    let (no, tam) = {
        let _t = comum::trava();
        limpa();
        let Some(e) = acha(SHM, id) else {
            return -EINVAL;
        };
        e.atime = agora();
        e.ultimo = eu();
        (e.dado, e.n)
    };
    let dica = if flags & SHM_RND != 0 {
        addr & !(PAGE - 1)
    } else {
        addr
    };
    let prot = if flags & SHM_RDONLY != 0 { 1 } else { 3 };
    let node = RamNode::segura(no);
    mm::mapeia_ram(&node, tam, prot, dica).map_or_else(|e| e, |a| a as i64)
}

pub fn shmdt(addr: u64) -> i64 {
    let r = mm::desmapeia_shm(addr);
    if r == 0 {
        let _t = comum::trava();
        limpa();
    }
    r
}

pub fn shmctl(id: u64, cmd: u64, buf: u64) -> i64 {
    let _t = comum::trava();
    limpa();
    let Some(e) = acha(SHM, id) else {
        return -EINVAL;
    };
    match cmd & 0xff {
        IPC_STAT => {
            if buf == 0 {
                return -EFAULT;
            }
            // SAFETY: struct shmid64_ds de 112 bytes do convidado.
            let p = unsafe { mem::slice_mut(buf, 112) };
            p.fill(0);
            perm(p, e);
            escreve_u64(p, 48, e.n);
            escreve_u64(p, 56, e.atime);
            escreve_u64(p, 64, e.dtime);
            escreve_u64(p, 72, e.ctime);
            escreve_u32(p, 80, e.criador);
            escreve_u32(p, 84, e.ultimo);
            escreve_u64(p, 88, RamNode::donos_externos(e.dado) as u64);
            0
        }
        IPC_SET => {
            if buf == 0 {
                return -EFAULT;
            }
            // SAFETY: struct shmid64_ds do convidado; o modo fica em perm.mode.
            e.mode = (unsafe { mem::read(buf + 20, 4) } & 0o777) as u32;
            e.ctime = agora();
            0
        }
        IPC_RMID => {
            e.dest = 1;
            e.dtime = agora();
            limpa();
            0
        }
        // SHM_LOCK e SHM_UNLOCK: a memória não vai para swap.
        11 | 12 => 0,
        _ => -EINVAL,
    }
}

// ---- semáforos ----

fn sems(e: &Ent) -> &'static mut [Sem] {
    // SAFETY: bloco de `n` semáforos, alocado em `semget`.
    unsafe { std::slice::from_raw_parts_mut(e.dado as *mut Sem, e.n as usize) }
}

pub fn semget(chave: u64, n: u64, flags: u64) -> i64 {
    pega(
        SEM,
        chave as i32,
        flags,
        |e| if n > e.n { Err(-EINVAL) } else { Ok(()) },
        || {
            if n == 0 || n > SEMMSL {
                return Err(-EINVAL);
            }
            let a = comum::aloca(n as usize * size_of::<Sem>()).ok_or(-ENOMEM)?;
            Ok((a, n))
        },
    )
}

fn derruba_sem(e: Ent) {
    comum::solta(e.dado, e.n as usize * size_of::<Sem>());
    tira(e.id, SEM);
}

/// Os ajustes de `SEM_UNDO` deste processo: (id, semáforo, soma).
static DESFAZ: Mutex<Vec<(u32, u16, i32)>> = Mutex::new(Vec::new());

#[derive(Clone, Copy)]
struct Op {
    num: u16,
    op: i16,
    flg: i16,
}

fn le_ops(sops: u64, n: u64) -> Vec<Op> {
    // SAFETY: vetor de struct sembuf (6 bytes) do convidado.
    let b = unsafe { mem::slice(sops, n as usize * 6) };
    b.chunks_exact(6)
        .map(|c| Op {
            num: u16::from_le_bytes([c[0], c[1]]),
            op: i16::from_le_bytes([c[2], c[3]]),
            flg: i16::from_le_bytes([c[4], c[5]]),
        })
        .collect()
}

/// Tenta o conjunto de operações de uma vez: `Some` com o resultado, ou `None` se precisa esperar.
fn tenta_ops(id: u64, ops: &[Op]) -> Option<i64> {
    let Some(e) = acha(SEM, id) else {
        return Some(-EIDRM);
    };
    let s = sems(e);
    let mut novo: Vec<i64> = s.iter().map(|x| i64::from(x.val)).collect();
    let mut espera = false;
    for o in ops {
        let v = &mut novo[usize::from(o.num)];
        match o.op.cmp(&0) {
            std::cmp::Ordering::Greater => {
                *v += i64::from(o.op);
                if *v > 32767 {
                    return Some(-ERANGE);
                }
            }
            std::cmp::Ordering::Equal => espera |= *v != 0,
            std::cmp::Ordering::Less => {
                *v += i64::from(o.op);
                espera |= *v < 0;
            }
        }
    }
    if espera {
        if ops.iter().any(|o| o.flg & IPC_NOWAIT as i16 != 0) {
            return Some(-EAGAIN);
        }
        return None;
    }
    for (x, v) in s.iter_mut().zip(novo) {
        x.val = v as u32;
    }
    for o in ops {
        s[usize::from(o.num)].pid = eu();
        if o.flg & SEM_UNDO != 0 {
            let mut d = DESFAZ.lock().expect("desfaz");
            let ajuste = -i32::from(o.op);
            match d.iter_mut().find(|x| x.0 == e.id && x.1 == o.num) {
                Some(x) => x.2 += ajuste,
                None => d.push((e.id, o.num, ajuste)),
            }
        }
    }
    e.atime = agora();
    Some(0)
}

pub fn semtimedop(id: u64, sops: u64, n: u64, ts: u64) -> i64 {
    if n == 0 {
        return -EINVAL;
    }
    if n > SEMOPM {
        return -E2BIG;
    }
    if sops == 0 {
        return -EFAULT;
    }
    let ops = le_ops(sops, n);
    let prazo = if ts == 0 {
        None
    } else {
        // SAFETY: struct timespec do convidado.
        let (s, ns) = unsafe { (mem::read(ts, 8), mem::read(ts + 8, 8)) };
        if ns >= 1_000_000_000 {
            return -EINVAL;
        }
        Some(Instant::now() + Duration::new(s, ns as u32))
    };
    {
        let _t = comum::trava();
        let Some(e) = acha(SEM, id) else {
            return -EINVAL;
        };
        if ops.iter().any(|o| u64::from(o.num) >= e.n) {
            return -EFBIG;
        }
        // Quem espera aparece nas contagens de GETNCNT e GETZCNT.
        let s = sems(e);
        for o in &ops {
            match o.op.cmp(&0) {
                std::cmp::Ordering::Less => s[usize::from(o.num)].ncnt += 1,
                std::cmp::Ordering::Equal => s[usize::from(o.num)].zcnt += 1,
                std::cmp::Ordering::Greater => {}
            }
        }
    }
    let r = fifo::espera(false, || {
        if let Some(r) = tenta_ops(id, &ops) {
            return Some(r);
        }
        prazo.filter(|p| Instant::now() >= *p).map(|_| -EAGAIN)
    });
    let _t = comum::trava();
    if let Some(e) = acha(SEM, id) {
        let s = sems(e);
        for o in &ops {
            let x = &mut s[usize::from(o.num)];
            match o.op.cmp(&0) {
                std::cmp::Ordering::Less => x.ncnt = x.ncnt.saturating_sub(1),
                std::cmp::Ordering::Equal => x.zcnt = x.zcnt.saturating_sub(1),
                std::cmp::Ordering::Greater => {}
            }
        }
    }
    r
}

pub fn semop(id: u64, sops: u64, n: u64) -> i64 {
    semtimedop(id, sops, n, 0)
}

pub fn semctl(id: u64, num: u64, cmd: u64, arg: u64) -> i64 {
    let _t = comum::trava();
    let Some(e) = acha(SEM, id) else {
        return -EINVAL;
    };
    let ec = *e;
    let s = sems(e);
    let item = |s: &'static mut [Sem]| s.get_mut(num as usize).ok_or(-EINVAL);
    match cmd & 0xff {
        IPC_RMID => {
            derruba_sem(ec);
            0
        }
        IPC_STAT => {
            if arg == 0 {
                return -EFAULT;
            }
            // SAFETY: struct semid64_ds de 104 bytes do convidado.
            let p = unsafe { mem::slice_mut(arg, 104) };
            p.fill(0);
            perm(p, &ec);
            escreve_u64(p, 48, ec.atime);
            escreve_u64(p, 64, ec.ctime);
            escreve_u64(p, 80, ec.n);
            0
        }
        IPC_SET => {
            if arg == 0 {
                return -EFAULT;
            }
            // SAFETY: struct semid64_ds do convidado.
            e.mode = (unsafe { mem::read(arg + 20, 4) } & 0o777) as u32;
            e.ctime = agora();
            0
        }
        11 => item(s).map_or_else(|e| e, |x| i64::from(crate::arvore::virt(x.pid))),
        12 => item(s).map_or_else(|e| e, |x| i64::from(x.val)),
        14 => item(s).map_or_else(|e| e, |x| i64::from(x.ncnt)),
        15 => item(s).map_or_else(|e| e, |x| i64::from(x.zcnt)),
        13 => {
            if arg == 0 {
                return -EFAULT;
            }
            // SAFETY: vetor de u16 com um valor por semáforo.
            let p = unsafe { mem::slice_mut(arg, s.len() * 2) };
            for (x, c) in s.iter().zip(p.chunks_exact_mut(2)) {
                c.copy_from_slice(&(x.val as u16).to_le_bytes());
            }
            0
        }
        16 => {
            if arg > 32767 {
                return -ERANGE;
            }
            match item(s) {
                Ok(x) => {
                    x.val = arg as u32;
                    // O ajuste de SEM_UNDO deste semáforo deixa de valer.
                    DESFAZ
                        .lock()
                        .expect("desfaz")
                        .retain(|d| !(d.0 == ec.id && u64::from(d.1) == num));
                    e.ctime = agora();
                    0
                }
                Err(e) => e,
            }
        }
        17 => {
            if arg == 0 {
                return -EFAULT;
            }
            // SAFETY: vetor de u16 com um valor por semáforo.
            let p = unsafe { mem::slice(arg, s.len() * 2) };
            if p.chunks_exact(2)
                .any(|c| u16::from_le_bytes([c[0], c[1]]) > 32767)
            {
                return -ERANGE;
            }
            for (x, c) in s.iter_mut().zip(p.chunks_exact(2)) {
                x.val = u32::from(u16::from_le_bytes([c[0], c[1]]));
            }
            DESFAZ.lock().expect("desfaz").retain(|d| d.0 != ec.id);
            e.ctime = agora();
            0
        }
        _ => -EINVAL,
    }
}

/// Na saída do processo: desfaz o que `SEM_UNDO` marcou.
pub fn encerra() {
    let d = std::mem::take(&mut *DESFAZ.lock().expect("desfaz"));
    if d.is_empty() {
        return;
    }
    let _t = comum::trava();
    for (id, num, ajuste) in d {
        if let Some(e) = acha(SEM, u64::from(id))
            && let Some(x) = sems(e).get_mut(usize::from(num))
        {
            x.val = (i64::from(x.val) + i64::from(ajuste)).clamp(0, 32767) as u32;
        }
    }
}

/// No filho do fork os ajustes do pai não valem.
pub fn no_filho() {
    DESFAZ.lock().expect("desfaz").clear();
}

// ---- filas de mensagens ----

fn fila(e: &Ent) -> &'static mut Fila {
    // SAFETY: bloco alocado em `msgget`.
    unsafe { &mut *(e.dado as *mut Fila) }
}

pub fn msgget(chave: u64, flags: u64) -> i64 {
    pega(
        MSG,
        chave as i32,
        flags,
        |_| Ok(()),
        || {
            let a = comum::aloca(size_of::<Fila>()).ok_or(-ENOMEM)?;
            // SAFETY: bloco zerado, recém-alocado.
            let f = unsafe { &mut *(a as *mut Fila) };
            f.qbytes = MSGMNB;
            f.ctime = agora();
            Ok((a, 0))
        },
    )
}

fn derruba_fila(e: Ent) {
    let f = fila(&e);
    // SAFETY: o vetor é de endereços de mensagens.
    for &m in unsafe { f.msgs.fatia::<u64>() }.iter() {
        // SAFETY: bloco de mensagem vivo.
        let len = unsafe { (*(m as *const Msg)).len } as usize;
        comum::solta(m, size_of::<Msg>() + len);
    }
    f.msgs.solta::<u64>();
    comum::solta(e.dado, size_of::<Fila>());
    tira(e.id, MSG);
}

pub fn msgsnd(id: u64, msgp: u64, tam: u64, flags: u64) -> i64 {
    if tam > MSGMAX {
        return -EINVAL;
    }
    if msgp == 0 {
        return -EFAULT;
    }
    // SAFETY: struct msgbuf do convidado: tipo e `tam` bytes de texto.
    let tipo = unsafe { mem::read(msgp, 8) } as i64;
    if tipo <= 0 {
        return -EINVAL;
    }
    // SAFETY: o texto vem logo depois do tipo.
    let texto = unsafe { mem::slice(msgp + 8, tam as usize) };
    fifo::espera(flags & IPC_NOWAIT != 0, || {
        let Some(e) = acha(MSG, id) else {
            return Some(-EIDRM);
        };
        let f = fila(e);
        if f.bytes + tam > f.qbytes {
            return None;
        }
        let Some(m) = comum::aloca(size_of::<Msg>() + tam as usize) else {
            return Some(-ENOMEM);
        };
        // SAFETY: bloco recém-alocado com espaço para o cabeçalho e o texto.
        unsafe {
            (*(m as *mut Msg)).tipo = tipo;
            (*(m as *mut Msg)).len = tam;
            mem::slice_mut(m + size_of::<Msg>() as u64, tam as usize).copy_from_slice(texto);
        }
        if f.msgs.empurra(m).is_none() {
            comum::solta(m, size_of::<Msg>() + tam as usize);
            return Some(-ENOMEM);
        }
        f.bytes += tam;
        f.stime = agora();
        f.lspid = eu();
        Some(0)
    })
}

pub fn msgrcv(id: u64, msgp: u64, tam: u64, tipo: u64, flags: u64) -> i64 {
    let tipo = tipo as i64;
    if msgp == 0 {
        return -EFAULT;
    }
    fifo::espera(flags & IPC_NOWAIT != 0, || {
        let Some(e) = acha(MSG, id) else {
            return Some(-EIDRM);
        };
        let f = fila(e);
        // SAFETY: o vetor é de endereços de mensagens.
        let lista = unsafe { f.msgs.fatia::<u64>() };
        let tipo_de = |a: u64| {
            // SAFETY: bloco de mensagem vivo.
            unsafe { (*(a as *const Msg)).tipo }
        };
        let escolhida = if tipo == 0 {
            (!lista.is_empty()).then_some(0)
        } else if tipo > 0 {
            if flags & MSG_EXCEPT != 0 {
                lista.iter().position(|&a| tipo_de(a) != tipo)
            } else {
                lista.iter().position(|&a| tipo_de(a) == tipo)
            }
        } else {
            // O menor tipo que não passe de |tipo|; o mais antigo desempata.
            let mut melhor: Option<usize> = None;
            for (i, &a) in lista.iter().enumerate() {
                let t = tipo_de(a);
                if t <= -tipo && melhor.is_none_or(|m| t < tipo_de(lista[m])) {
                    melhor = Some(i);
                }
            }
            melhor
        };
        let Some(i) = escolhida else {
            return if flags & IPC_NOWAIT != 0 {
                Some(-ENOMSG)
            } else {
                None
            };
        };
        let m = lista[i];
        // SAFETY: bloco de mensagem vivo.
        let (t, len) = unsafe { ((*(m as *const Msg)).tipo, (*(m as *const Msg)).len) };
        if len > tam && flags & MSG_NOERROR == 0 {
            return Some(-E2BIG);
        }
        let n = len.min(tam);
        // SAFETY: o convidado deu espaço para o tipo e `tam` bytes.
        unsafe {
            mem::write(msgp, 8, t as u64);
            mem::slice_mut(msgp + 8, n as usize)
                .copy_from_slice(mem::slice(m + size_of::<Msg>() as u64, n as usize));
        }
        f.msgs.remove::<u64>(i);
        f.bytes -= len;
        f.rtime = agora();
        f.lrpid = eu();
        comum::solta(m, size_of::<Msg>() + len as usize);
        Some(n as i64)
    })
}

pub fn msgctl(id: u64, cmd: u64, buf: u64) -> i64 {
    let _t = comum::trava();
    let Some(e) = acha(MSG, id) else {
        return -EINVAL;
    };
    let ec = *e;
    let f = fila(&ec);
    match cmd & 0xff {
        IPC_RMID => {
            derruba_fila(ec);
            0
        }
        IPC_STAT => {
            if buf == 0 {
                return -EFAULT;
            }
            // SAFETY: struct msqid64_ds de 120 bytes do convidado.
            let p = unsafe { mem::slice_mut(buf, 120) };
            p.fill(0);
            perm(p, &ec);
            escreve_u64(p, 48, f.stime);
            escreve_u64(p, 56, f.rtime);
            escreve_u64(p, 64, f.ctime);
            escreve_u64(p, 72, f.bytes);
            escreve_u64(p, 80, f.msgs.len() as u64);
            escreve_u64(p, 88, f.qbytes);
            escreve_u32(p, 96, crate::arvore::virt(f.lspid));
            escreve_u32(p, 100, crate::arvore::virt(f.lrpid));
            0
        }
        IPC_SET => {
            if buf == 0 {
                return -EFAULT;
            }
            // SAFETY: struct msqid64_ds do convidado.
            let (modo, q) = unsafe { (mem::read(buf + 20, 4), mem::read(buf + 88, 8)) };
            e.mode = (modo & 0o777) as u32;
            f.qbytes = q;
            f.ctime = agora();
            0
        }
        _ => -EINVAL,
    }
}

// ---- filas de mensagens POSIX ----

const NOME_MQ: usize = 256;

#[repr(C)]
struct Mq {
    /// Descritores abertos em todos os processos (e a caminho por `SCM_RIGHTS`).
    refs: u32,
    /// Sem nome: some quando o último descritor fechar.
    removida: u32,
    maxmsg: u64,
    msgsize: u64,
    /// Blocos de mensagem (prioridade no tipo), da maior prioridade para a menor.
    msgs: comum::Vetor,
    /// Quem pediu `mq_notify` (pid 0 = ninguém) e o sinal (0 = `SIGEV_NONE`).
    avisa_pid: u32,
    avisa_sinal: u32,
    /// `SIGEV_THREAD`: 1 registrado, 2 disparado e ainda não entregue (o aviso é uma mensagem de
    /// 32 bytes num soquete netlink do convidado, como no kernel).
    avisa_thread: u32,
    avisa_fd: u32,
    cookie: [u8; 32],
    /// Quantos processos esperam em `mq_receive`.
    esperando: u32,
    nome_len: u32,
    nome: [u8; NOME_MQ],
}

/// As filas que este processo tem abertas, uma entrada por descritor.
static MQ_LOCAIS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn mq(a: u64) -> &'static mut Mq {
    // SAFETY: bloco alocado em `abre`, vivo enquanto `refs > 0` ou com nome.
    unsafe { &mut *(a as *mut Mq) }
}

fn nome_mq(m: &Mq) -> &[u8] {
    &m.nome[..m.nome_len as usize]
}

fn apaga_mq(a: u64) {
    let m = mq(a);
    // SAFETY: o vetor é de endereços de mensagens.
    for &b in unsafe { m.msgs.fatia::<u64>() }.iter() {
        // SAFETY: bloco de mensagem vivo.
        let len = unsafe { (*(b as *const Msg)).len } as usize;
        comum::solta(b, size_of::<Msg>() + len);
    }
    m.msgs.solta::<u64>();
    comum::solta(a, size_of::<Mq>());
}

/// O descritor de uma fila POSIX: a fila fica na memória comum.
pub struct FilaMq {
    q: u64,
    pub le: bool,
    pub escreve: bool,
}

/// `mq_open`: `attr` é o `struct mq_attr` do convidado (0 = padrão).
pub fn mq_abre(nome: &str, oflag: u64, attr: u64) -> Result<FilaMq, i64> {
    const O_CREAT: u64 = 0o100;
    const O_EXCL: u64 = 0o200;
    if nome.is_empty() || nome.contains('/') {
        return Err(-EINVAL);
    }
    if nome.len() >= NOME_MQ {
        return Err(-ENAMETOOLONG);
    }
    let _t = comum::trava();
    let achada = ents().iter().find(|e| {
        e.tipo == MQ
            && e.ns == ns()
            && nome_mq(mq(e.dado)) == nome.as_bytes()
            && mq(e.dado).removida == 0
    });
    let q = if let Some(e) = achada {
        if oflag & O_CREAT != 0 && oflag & O_EXCL != 0 {
            return Err(-EEXIST);
        }
        e.dado
    } else {
        if oflag & O_CREAT == 0 {
            return Err(-ENOENT);
        }
        let (maxmsg, msgsize) = if attr == 0 {
            (10, 8192)
        } else {
            // SAFETY: struct mq_attr do convidado: flags, maxmsg, msgsize, curmsgs.
            unsafe { (mem::read(attr + 8, 8), mem::read(attr + 16, 8)) }
        };
        if maxmsg == 0 || maxmsg > 65536 || msgsize == 0 || msgsize > 1 << 24 {
            return Err(-EINVAL);
        }
        if ents().len() >= IDS_MAX {
            return Err(-ENOSPC);
        }
        let q = comum::aloca(size_of::<Mq>()).ok_or(-ENOMEM)?;
        let m = mq(q);
        m.maxmsg = maxmsg;
        m.msgsize = msgsize;
        m.nome_len = nome.len() as u32;
        m.nome[..nome.len()].copy_from_slice(nome.as_bytes());
        let r = reg();
        let id = r.prox;
        r.prox += 1;
        let e = Ent {
            tipo: MQ,
            id,
            chave: 0,
            dado: q,
            n: 0,
            mode: 0o600,
            dest: 0,
            criador: eu(),
            ultimo: 0,
            ctime: agora(),
            atime: 0,
            dtime: 0,
            ns: ns(),
            _p: 0,
        };
        if r.ents.empurra(e).is_none() {
            comum::solta(q, size_of::<Mq>());
            return Err(-ENOMEM);
        }
        q
    };
    mq(q).refs += 1;
    MQ_LOCAIS.lock().expect("mq locais").push(q);
    let acc = oflag & 3;
    Ok(FilaMq {
        q,
        le: acc != 1,
        escreve: acc != 0,
    })
}

/// O prazo absoluto (relógio de parede) de `mq_timed*`, como instante.
fn prazo_abs(ts: u64) -> Result<Option<Instant>, i64> {
    if ts == 0 {
        return Ok(None);
    }
    // SAFETY: struct timespec do convidado.
    let (s, ns) = unsafe { (mem::read(ts, 8), mem::read(ts + 8, 8)) };
    if ns >= 1_000_000_000 {
        return Err(-EINVAL);
    }
    let alvo = Duration::new(s, ns as u32);
    let agora = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Ok(Some(Instant::now() + alvo.saturating_sub(agora)))
}

/// Cancela o pedido de aviso; o thread do `SIGEV_THREAD` é liberado com o cookie "removido".
fn desfaz_aviso(m: &mut Mq) {
    if m.avisa_thread == 1 {
        m.cookie[31] = NOTIFY_REMOVED;
        entrega_cookie(m);
    }
    m.avisa_pid = 0;
    m.avisa_sinal = 0;
    m.avisa_thread = 0;
}

const NOTIFY_WOKENUP: u8 = 1;
const NOTIFY_REMOVED: u8 = 2;

/// Entrega o cookie de `SIGEV_THREAD` ao soquete netlink do convidado (neste processo).
fn entrega_cookie(m: &mut Mq) {
    m.avisa_thread = 0;
    m.avisa_pid = 0;
    m.avisa_sinal = 0;
    if let Some(s) = crate::files::soquete(u64::from(m.avisa_fd)) {
        s.injeta_netlink(&m.cookie);
    }
}

/// Neste processo: entrega os avisos de `SIGEV_THREAD` que outro processo disparou.
pub fn entrega_avisos_mq() {
    let _t = comum::trava();
    let locais: Vec<u64> = MQ_LOCAIS.lock().expect("mutex de filas").clone();
    for q in locais {
        let m = mq(q);
        if m.avisa_thread == 2 && m.avisa_pid == eu() {
            entrega_cookie(m);
        }
    }
}

fn avisa(m: &mut Mq) {
    if m.avisa_pid == 0 {
        return;
    }
    let (pid, sinal) = (m.avisa_pid, m.avisa_sinal);
    if m.avisa_thread == 1 {
        m.cookie[31] = NOTIFY_WOKENUP;
        if pid == eu() {
            entrega_cookie(m);
        } else {
            m.avisa_thread = 2;
            crate::arvore::avisa_mq(pid);
        }
        return;
    }
    m.avisa_pid = 0;
    m.avisa_sinal = 0;
    if sinal != 0 {
        crate::arvore::kill(crate::arvore::virt(pid) as i32, sinal);
    }
}

impl FilaMq {
    /// (pode ler, pode escrever) para o poll.
    pub fn pronto(&self) -> (bool, bool) {
        let _t = comum::trava();
        let m = mq(self.q);
        (m.msgs.len() > 0, (m.msgs.len() as u64) < m.maxmsg)
    }

    pub fn envia(&self, msg: u64, len: u64, prio: u64, ts: u64, sem_espera: bool) -> i64 {
        if !self.escreve {
            return -EBADF;
        }
        if prio >= 32768 {
            return -EINVAL;
        }
        let prazo = match prazo_abs(ts) {
            Ok(p) => p,
            Err(e) => return e,
        };
        {
            let _t = comum::trava();
            if len > mq(self.q).msgsize {
                return -EMSGSIZE;
            }
        }
        // SAFETY: `len` bytes de mensagem do convidado.
        let texto = unsafe { mem::slice(msg, len as usize) };
        let mut primeira = true;
        fifo::espera(sem_espera, || {
            let m = mq(self.q);
            if (m.msgs.len() as u64) >= m.maxmsg {
                if !primeira && prazo.is_some_and(|p| Instant::now() >= p) {
                    return Some(-ETIMEDOUT);
                }
                primeira = false;
                return None;
            }
            let Some(b) = comum::aloca(size_of::<Msg>() + len as usize) else {
                return Some(-ENOMEM);
            };
            // SAFETY: bloco recém-alocado com espaço para o cabeçalho e o texto.
            unsafe {
                (*(b as *mut Msg)).tipo = prio as i64;
                (*(b as *mut Msg)).len = len;
                mem::slice_mut(b + size_of::<Msg>() as u64, len as usize).copy_from_slice(texto);
            }
            // SAFETY: o vetor é de endereços de mensagens.
            let lista = unsafe { m.msgs.fatia::<u64>() };
            // SAFETY: blocos de mensagem vivos.
            let pos = lista
                .iter()
                .position(|&x| unsafe { (*(x as *const Msg)).tipo } < prio as i64)
                .unwrap_or(lista.len());
            let estava_vazia = lista.is_empty();
            if m.msgs.insere(pos, b).is_none() {
                comum::solta(b, size_of::<Msg>() + len as usize);
                return Some(-ENOMEM);
            }
            if estava_vazia && m.esperando == 0 {
                avisa(m);
            }
            Some(0)
        })
    }

    pub fn recebe(&self, buf: u64, tam: u64, prio: u64, ts: u64, sem_espera: bool) -> i64 {
        if !self.le {
            return -EBADF;
        }
        let prazo = match prazo_abs(ts) {
            Ok(p) => p,
            Err(e) => return e,
        };
        {
            let _t = comum::trava();
            if tam < mq(self.q).msgsize {
                return -EMSGSIZE;
            }
            mq(self.q).esperando += 1;
        }
        let mut primeira = true;
        let r = fifo::espera(sem_espera, || {
            let m = mq(self.q);
            if m.msgs.len() == 0 {
                if !primeira && prazo.is_some_and(|p| Instant::now() >= p) {
                    return Some(-ETIMEDOUT);
                }
                primeira = false;
                return None;
            }
            // SAFETY: o vetor é de endereços de mensagens.
            let b = unsafe { m.msgs.fatia::<u64>() }[0];
            m.msgs.remove::<u64>(0);
            // SAFETY: bloco de mensagem vivo; o convidado deu `tam >= msgsize` bytes.
            unsafe {
                let (p, len) = ((*(b as *const Msg)).tipo, (*(b as *const Msg)).len);
                mem::slice_mut(buf, len as usize)
                    .copy_from_slice(mem::slice(b + size_of::<Msg>() as u64, len as usize));
                if prio != 0 {
                    mem::write(prio, 4, p as u64);
                }
                comum::solta(b, size_of::<Msg>() + len as usize);
                Some(len as i64)
            }
        });
        let _t = comum::trava();
        let m = mq(self.q);
        m.esperando = m.esperando.saturating_sub(1);
        r
    }

    /// `mq_notify`: `sev` é o `struct sigevent` do convidado (0 desfaz o pedido).
    pub fn notifica(&self, sev: u64) -> i64 {
        let _t = comum::trava();
        let m = mq(self.q);
        if sev == 0 {
            if m.avisa_pid == eu() {
                desfaz_aviso(m);
            }
            return 0;
        }
        // SAFETY: struct sigevent do convidado: signo em 8 e notify em 12.
        let (signo, como) =
            unsafe { (mem::read(sev + 8, 4) as u32, mem::read(sev + 12, 4) as u32) };
        let sinal = match como {
            // SIGEV_SIGNAL e SIGEV_NONE.
            0 if signo == 0 || signo > 64 => return -EINVAL,
            0 => signo,
            1 => 0,
            // SIGEV_THREAD: o signo é o descritor de um soquete netlink e o valor aponta para o
            // cookie de 32 bytes que o aviso devolve.
            2 => 0,
            _ => return -ENOSYS,
        };
        if m.avisa_pid != 0 && crate::arvore::pids().contains(&m.avisa_pid) {
            return -EBUSY;
        }
        m.avisa_thread = 0;
        if como == 2 {
            // SAFETY: sigev_value.sival_ptr no início do struct, apontando para 32 bytes.
            let ptr = unsafe { mem::read(sev, 8) };
            if crate::files::soquete(u64::from(signo)).is_none() {
                return -EBADF;
            }
            if ptr == 0 {
                return -EFAULT;
            }
            // SAFETY: cookie de 32 bytes do convidado.
            m.cookie.copy_from_slice(unsafe { mem::slice(ptr, 32) });
            m.avisa_thread = 1;
            m.avisa_fd = signo;
        }
        m.avisa_pid = eu();
        m.avisa_sinal = sinal;
        0
    }

    /// `mq_getsetattr`: devolve os atributos em `velho`; só `mq_flags` muda.
    pub fn atributos(
        &self,
        novo: u64,
        velho: u64,
        sem_espera: &std::sync::atomic::AtomicBool,
    ) -> i64 {
        use std::sync::atomic::Ordering::Relaxed;
        let _t = comum::trava();
        let m = mq(self.q);
        if velho != 0 {
            // SAFETY: struct mq_attr de 64 bytes do convidado.
            let p = unsafe { mem::slice_mut(velho, 64) };
            p.fill(0);
            escreve_u64(p, 0, if sem_espera.load(Relaxed) { 0o4000 } else { 0 });
            escreve_u64(p, 8, m.maxmsg);
            escreve_u64(p, 16, m.msgsize);
            escreve_u64(p, 24, m.msgs.len() as u64);
        }
        if novo != 0 {
            // SAFETY: struct mq_attr do convidado.
            let flags = unsafe { mem::read(novo, 8) };
            sem_espera.store(flags & 0o4000 != 0, Relaxed);
        }
        0
    }

    /// Para `SCM_RIGHTS`: o descritor a caminho segura a fila.
    pub fn em_voo(&self) -> u64 {
        let _t = comum::trava();
        mq(self.q).refs += 1;
        self.q
    }

    /// O descritor que chegou: fica com a referência que estava a caminho.
    pub fn chegou(q: u64, le: bool, escreve: bool) -> FilaMq {
        MQ_LOCAIS.lock().expect("mq locais").push(q);
        FilaMq { q, le, escreve }
    }
}

impl Drop for FilaMq {
    fn drop(&mut self) {
        let _t = comum::trava();
        {
            let mut l = MQ_LOCAIS.lock().expect("mq locais");
            if let Some(i) = l.iter().position(|&q| q == self.q) {
                l.remove(i);
            }
        }
        let m = mq(self.q);
        if m.avisa_pid == eu() {
            desfaz_aviso(m);
            m.avisa_pid = 0;
        }
        m.refs = m.refs.saturating_sub(1);
        if m.refs == 0 && m.removida != 0 {
            apaga_mq(self.q);
        }
    }
}

/// `mq_unlink`: tira o nome; a fila some quando o último descritor fechar.
pub fn mq_unlink(nome: &str) -> i64 {
    let _t = comum::trava();
    let Some(i) = ents().iter().position(|e| {
        e.tipo == MQ
            && e.ns == ns()
            && nome_mq(mq(e.dado)) == nome.as_bytes()
            && mq(e.dado).removida == 0
    }) else {
        return -ENOENT;
    };
    let q = ents()[i].dado;
    reg().ents.remove::<Ent>(i);
    let m = mq(q);
    m.removida = 1;
    if m.refs == 0 {
        apaga_mq(q);
    }
    0
}

/// No pai, logo depois do fork: o filho herda os descritores de fila abertos.
pub fn pro_filho(_filho: u32) {
    let _t = comum::trava();
    for &q in MQ_LOCAIS.lock().expect("mq locais").iter() {
        mq(q).refs += 1;
    }
}

// ---- nomes do sistema e espaços de nomes ----

const CLONE_FS: u64 = 0x200;
const CLONE_FILES: u64 = 0x400;
const CLONE_NEWNS: u64 = 0x2_0000;
const CLONE_SYSVSEM: u64 = 0x4_0000;
const CLONE_NEWCGROUP: u64 = 0x0200_0000;
const CLONE_NEWUTS: u64 = 0x0400_0000;
const CLONE_NEWIPC: u64 = 0x0800_0000;
const CLONE_NEWUSER: u64 = 0x1000_0000;
const CLONE_NEWPID: u64 = 0x2000_0000;
const CLONE_NEWNET: u64 = 0x4000_0000;

fn nome_de(n: &Nome, padrao: &str) -> String {
    if n.definido == 0 {
        return padrao.into();
    }
    String::from_utf8_lossy(&n.b[..n.len as usize]).into_owned()
}

/// O hostname (`dominio == false`) ou o nome de domínio, como o `uname` os mostra.
pub fn uts(dominio: bool) -> String {
    let i = usize::from(dominio);
    let padrao = if dominio { "(none)" } else { "elfo" };
    if let Some(l) = UTS_LOCAL.lock().expect("uts").as_ref() {
        return nome_de(&l[i], padrao);
    }
    let _t = comum::trava();
    let r = reg();
    nome_de(if dominio { &r.dominio } else { &r.host }, padrao)
}

/// `sethostname` e `setdomainname`.
pub fn define_uts(dominio: bool, nome: u64, len: u64) -> i64 {
    if len > 64 {
        return -EINVAL;
    }
    if nome == 0 {
        return -EFAULT;
    }
    let mut n = Nome {
        definido: 1,
        len: len as u32,
        b: [0; 65],
    };
    // SAFETY: `len` bytes do convidado.
    n.b[..len as usize].copy_from_slice(unsafe { mem::slice(nome, len as usize) });
    let i = usize::from(dominio);
    if let Some(l) = UTS_LOCAL.lock().expect("uts").as_mut() {
        l[i] = n;
        return 0;
    }
    let _t = comum::trava();
    let r = reg();
    *(if dominio { &mut r.dominio } else { &mut r.host }) = n;
    0
}

/// `unshare`: o que o Windows não separa, o loader separa por conta própria.
pub fn unshare(flags: u64) -> i64 {
    let conhecidas = CLONE_FS
        | CLONE_FILES
        | CLONE_NEWNS
        | CLONE_SYSVSEM
        | CLONE_NEWCGROUP
        | CLONE_NEWUTS
        | CLONE_NEWIPC
        | CLONE_NEWUSER
        | CLONE_NEWPID
        | CLONE_NEWNET;
    if flags & !conhecidas != 0 {
        return -EINVAL;
    }
    // Sem como dar ao processo uma numeração de pids ou uma pilha de rede só dele.
    if flags & (CLONE_NEWPID | CLONE_NEWNET) != 0 {
        return -EPERM;
    }
    if flags & CLONE_NEWUTS != 0 {
        let atual = [uts_nome(false), uts_nome(true)];
        *UTS_LOCAL.lock().expect("uts") = Some(atual);
    }
    if flags & CLONE_NEWIPC != 0 {
        let _t = comum::trava();
        let r = reg();
        r.prox_ns += 1;
        IPC_NS.store(r.prox_ns, std::sync::atomic::Ordering::Relaxed);
        DESFAZ.lock().expect("desfaz").clear();
    }
    0
}

fn uts_nome(dominio: bool) -> Nome {
    let s = uts(dominio);
    let mut n = Nome {
        definido: 1,
        len: s.len() as u32,
        b: [0; 65],
    };
    n.b[..s.len()].copy_from_slice(s.as_bytes());
    n
}
