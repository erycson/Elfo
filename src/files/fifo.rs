//! FIFO (`mkfifo`): um pipe com nome. O anel de bytes e as contagens de leitores e escritores
//! ficam na memória comum da árvore, então qualquer processo que abra o nome chega ao mesmo
//! pipe, tenha ou não nascido do mesmo fork. O Windows só tem pipe nomeado 1:1, que não serve.

use crate::arvore;
use crate::ram::{RamNode, comum};
use crate::sys::errno::*;
use crate::{sinais, threads};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Capacidade do pipe do Linux (`F_GETPIPE_SZ`).
const CAP: usize = 65536;
/// Até aqui a escrita é atômica (`PIPE_BUF`).
const ATOMICO: usize = 4096;
const SLOTS: usize = 64;

#[repr(C)]
#[derive(Clone, Copy)]
struct Slot {
    /// pid + 1; 0 é livre. O pid 0 guarda os descritores a caminho por `SCM_RIGHTS`.
    chave: u64,
    leitores: u32,
    escritores: u32,
}

#[repr(C)]
struct Anel {
    escrito: u64,
    lido: u64,
    /// Quantas aberturas de leitura e de escrita já houve (o encontro do `open`).
    aberturas_l: u64,
    aberturas_e: u64,
    slots: [Slot; SLOTS],
    dados: [u8; CAP],
}

fn eu() -> u32 {
    std::process::id()
}

fn registro() -> &'static mut comum::Vetor {
    let p = comum::raiz_dos_fifos();
    // SAFETY: campo do cabeçalho; zero é "ainda não criado". Com a trava tomada.
    unsafe {
        if *p == 0 {
            *p = comum::aloca(size_of::<comum::Vetor>()).expect("memoria comum");
        }
        &mut *(*p as *mut comum::Vetor)
    }
}

/// O anel do FIFO `chave`, criado se ainda não existe. Com a trava tomada.
fn anel_de(chave: u64) -> Result<u64, i64> {
    // SAFETY: o registro é de (chave, anel).
    if let Some(e) = unsafe { registro().fatia::<(u64, u64)>() }
        .iter()
        .find(|e| e.0 == chave)
    {
        return Ok(e.1);
    }
    let a = comum::aloca(size_of::<Anel>()).ok_or(-ENOMEM)?;
    registro().empurra((chave, a)).expect("memoria comum");
    Ok(a)
}

fn anel<'a>(a: u64) -> &'a mut Anel {
    // SAFETY: o anel vive enquanto algum descritor o segura; com a trava tomada.
    unsafe { &mut *(a as *mut Anel) }
}

fn vivo(chave: u64) -> bool {
    let pid = (chave - 1) as u32;
    pid == 0 || pid == eu() || arvore::pids().contains(&pid)
}

/// Quantas pontas de leitura (ou de escrita) há em processos vivos.
fn pontas(a: &Anel, escrita: bool) -> u32 {
    let n = |s: &Slot| if escrita { s.escritores } else { s.leitores };
    let meu = a.slots.iter().find(|s| s.chave == u64::from(eu()) + 1);
    if meu.is_some_and(|s| n(s) > 0) {
        return 1;
    }
    a.slots
        .iter()
        .filter(|s| s.chave != 0 && n(s) > 0 && vivo(s.chave))
        .map(n)
        .sum()
}

/// Soma `l` leitores e `e` escritores do processo `pid` (que pode ser 0). Com a trava tomada.
fn conta(a: &mut Anel, pid: u32, l: i64, e: i64) -> Result<(), i64> {
    let chave = u64::from(pid) + 1;
    let i = match a.slots.iter().position(|s| s.chave == chave) {
        Some(i) => i,
        None => {
            let i = a
                .slots
                .iter()
                .position(|s| s.chave == 0)
                .ok_or(-ENFILE)?;
            a.slots[i] = Slot {
                chave,
                leitores: 0,
                escritores: 0,
            };
            i
        }
    };
    let s = &mut a.slots[i];
    s.leitores = (i64::from(s.leitores) + l).max(0) as u32;
    s.escritores = (i64::from(s.escritores) + e).max(0) as u32;
    if s.leitores == 0 && s.escritores == 0 {
        s.chave = 0;
    }
    Ok(())
}

/// Os FIFOs que este processo tem abertos: (chave, anel), um por ponta.
static LOCAIS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// No pai, logo depois do fork e ainda na trava: o filho herda as pontas abertas.
pub fn pro_filho(filho: u32) {
    let _t = comum::trava();
    let mut feitos: Vec<u64> = Vec::new();
    for &(_, a) in LOCAIS.lock().expect("fifos locais").iter() {
        if feitos.contains(&a) {
            continue;
        }
        feitos.push(a);
        let a = anel(a);
        // Um processo morto pode ter tido o mesmo pid.
        if let Some(s) = a.slots.iter_mut().find(|s| s.chave == u64::from(filho) + 1) {
            s.chave = 0;
        }
        let Some(&meu) = a.slots.iter().find(|s| s.chave == u64::from(eu()) + 1) else {
            continue;
        };
        let _ = conta(
            a,
            filho,
            i64::from(meu.leitores),
            i64::from(meu.escritores),
        );
    }
}

/// Uma abertura do FIFO: o que o descritor segura.
pub struct Fifo {
    chave: u64,
    anel: u64,
    pub le: bool,
    pub escreve: bool,
    nome: String,
    /// O arquivo em RAM que dá nome ao FIFO (os atributos vêm dele).
    pub no: Option<Arc<RamNode>>,
}

impl Fifo {
    /// Abre. `acc` é `O_ACCMODE`. Sem `sem_espera`, só `espera_encontro` espera a outra ponta.
    pub fn abre(
        chave: u64,
        no: Option<Arc<RamNode>>,
        nome: String,
        acc: u64,
        sem_espera: bool,
    ) -> Result<(Fifo, [u64; 2]), i64> {
        let (le, escreve) = match acc {
            0 => (true, false),
            1 => (false, true),
            _ => (true, true),
        };
        let _t = comum::trava();
        let a = anel_de(chave)?;
        let r = anel(a);
        if escreve && !le && sem_espera && pontas(r, false) == 0 {
            talvez_solta(chave, a);
            return Err(-ENXIO);
        }
        let gens = [r.aberturas_l, r.aberturas_e];
        if let Err(e) = conta(r, eu(), i64::from(le), i64::from(escreve)) {
            talvez_solta(chave, a);
            return Err(e);
        }
        r.aberturas_l += u64::from(le);
        r.aberturas_e += u64::from(escreve);
        LOCAIS.lock().expect("fifos locais").push((chave, a));
        Ok((
            Fifo {
                chave,
                anel: a,
                le,
                escreve,
                nome,
                no,
            },
            gens,
        ))
    }

    pub fn nome(&self) -> &str {
        &self.nome
    }

    pub fn chave(&self) -> u64 {
        self.chave
    }

    /// O `open` bloqueante de uma só ponta espera a outra aparecer.
    pub fn encontro(&self, gens: [u64; 2]) -> Option<i64> {
        let _t = comum::trava();
        let a = anel(self.anel);
        if self.le && self.escreve {
            return Some(0);
        }
        let (aberturas, antes, outra) = if self.le {
            (a.aberturas_e, gens[1], true)
        } else {
            (a.aberturas_l, gens[0], false)
        };
        (aberturas != antes || pontas(a, outra) > 0).then_some(0)
    }

    /// (leitura, escrita) para poll.
    pub fn pronto(&self) -> (bool, bool) {
        let _t = comum::trava();
        let a = anel(self.anel);
        let le = self.le && (a.escrito > a.lido || pontas(a, true) == 0);
        let escreve = self.escreve
            && (CAP - (a.escrito - a.lido) as usize >= ATOMICO || pontas(a, false) == 0);
        (le, escreve)
    }

    /// Uma tentativa de leitura; `None` se precisa esperar.
    pub fn tenta_le(&self, buf: &mut [u8]) -> Option<i64> {
        if !self.le {
            return Some(-EBADF);
        }
        let a = anel(self.anel);
        let usado = (a.escrito - a.lido) as usize;
        if usado == 0 {
            return (pontas(a, true) == 0).then_some(0);
        }
        let n = usado.min(buf.len());
        let ini = (a.lido % CAP as u64) as usize;
        let ate_fim = n.min(CAP - ini);
        buf[..ate_fim].copy_from_slice(&a.dados[ini..ini + ate_fim]);
        buf[ate_fim..n].copy_from_slice(&a.dados[..n - ate_fim]);
        a.lido += n as u64;
        Some(n as i64)
    }

    /// Uma tentativa de escrita do que falta em `data`; `None` se precisa esperar.
    pub fn tenta_escreve(&self, data: &[u8]) -> Option<i64> {
        if !self.escreve {
            return Some(-EBADF);
        }
        let a = anel(self.anel);
        if pontas(a, false) == 0 {
            return Some(-EPIPE);
        }
        let livre = CAP - (a.escrito - a.lido) as usize;
        // Até `PIPE_BUF` é tudo ou nada; o resto entra aos pedaços.
        let precisa = if data.len() <= ATOMICO { data.len() } else { 1 };
        if livre < precisa {
            return None;
        }
        let n = livre.min(data.len());
        let ini = (a.escrito % CAP as u64) as usize;
        let ate_fim = n.min(CAP - ini);
        a.dados[ini..ini + ate_fim].copy_from_slice(&data[..ate_fim]);
        a.dados[..n - ate_fim].copy_from_slice(&data[ate_fim..n]);
        a.escrito += n as u64;
        Some(n as i64)
    }

    /// Bytes à espera de leitura (`FIONREAD`).
    pub fn usado(&self) -> usize {
        let _t = comum::trava();
        let a = anel(self.anel);
        (a.escrito - a.lido) as usize
    }
}

/// Apaga o anel se ninguém vivo o tem aberto: o pipe perde o que guardava. Com a trava tomada.
fn talvez_solta(chave: u64, a: u64) {
    let r = anel(a);
    if pontas(r, false) + pontas(r, true) > 0 {
        return;
    }
    let reg = registro();
    // SAFETY: o registro é de (chave, anel).
    if let Some(i) = unsafe { reg.fatia::<(u64, u64)>() }
        .iter()
        .position(|e| e.0 == chave)
    {
        reg.remove::<(u64, u64)>(i);
    }
    comum::solta(a, size_of::<Anel>());
}

impl Drop for Fifo {
    fn drop(&mut self) {
        let _t = comum::trava();
        {
            let mut l = LOCAIS.lock().expect("fifos locais");
            if let Some(i) = l.iter().position(|&(_, a)| a == self.anel) {
                l.remove(i);
            }
        }
        let a = anel(self.anel);
        let _ = conta(a, eu(), -i64::from(self.le), -i64::from(self.escreve));
        talvez_solta(self.chave, self.anel);
    }
}

/// Para `SCM_RIGHTS`: a ponta passa a constar como a caminho (pid 0) até alguém recebê-la.
pub fn em_voo(f: &Fifo) {
    let _t = comum::trava();
    let _ = conta(
        anel(f.anel),
        0,
        i64::from(f.le),
        i64::from(f.escreve),
    );
}

/// O descritor que chegou: a ponta deixa de estar a caminho.
pub fn recebe(chave: u64, le: bool, escreve: bool, nome: String) -> Result<Fifo, i64> {
    let _t = comum::trava();
    let a = anel_de(chave)?;
    let r = anel(a);
    conta(r, eu(), i64::from(le), i64::from(escreve))?;
    let _ = conta(r, 0, -i64::from(le), -i64::from(escreve));
    LOCAIS.lock().expect("fifos locais").push((chave, a));
    Ok(Fifo {
        chave,
        anel: a,
        le,
        escreve,
        nome,
        no: None,
    })
}

/// Espera até `tenta` dar resultado, ser interrompida ou o descritor não esperar.
pub fn espera(sem_espera: bool, mut tenta: impl FnMut() -> Option<i64>) -> i64 {
    loop {
        {
            let _t = comum::trava();
            if let Some(r) = tenta() {
                return r;
            }
        }
        if sem_espera {
            return -EAGAIN;
        }
        if sinais::entrega() || threads::morrendo() {
            return -ERESTART;
        }
        sinais::dorme(Duration::from_millis(1));
    }
}
