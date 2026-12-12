//! Portas de rede do contêiner. O convidado enxerga as suas próprias portas (dois contêineres
//! podem escutar na 80 ao mesmo tempo); no host cada uma vira uma porta real:
//!
//! - publicada (`ports: "8080:80"`): a porta do convidado 80 é a 8080 do host;
//! - não publicada: o sistema escolhe uma porta livre, e só o contêiner a alcança, pela 80.
//!
//! A tabela convidado → real fica em arquivos da pasta temporária do contêiner (os processos
//! são do Windows e não dividem memória) e em memória, onde só as respostas certas ficam. A
//! volta (real → convidado) vale só na memória: o `fork` a herda, e os endereços que o convidado
//! vê (getsockname, accept, recvfrom) mostram a porta dele.

use crate::arvore;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static PUBLICADAS: Mutex<Vec<(u16, u16)>> = Mutex::new(Vec::new());
/// `network_mode: host`: as portas do convidado são as do host.
static HOST: AtomicBool = AtomicBool::new(false);
/// `none` e `internal`: o convidado só alcança o próprio contêiner.
static FECHADA: AtomicBool = AtomicBool::new(false);
static IDA: Mutex<Option<HashMap<u16, u16>>> = Mutex::new(None);
static VOLTA: Mutex<Option<HashMap<u16, u16>>> = Mutex::new(None);

fn pasta() -> PathBuf {
    let p = std::env::temp_dir().join(format!("elfo-portas-{}", arvore::raiz()));
    let _ = std::fs::create_dir_all(&p);
    p
}

/// Começa um contêiner: (porta do host, porta do convidado) e o modo de rede.
pub fn inicia(publicadas: &[(u16, u16)], rede: crate::compose::Rede) {
    let host = rede == crate::compose::Rede::Host;
    FECHADA.store(
        matches!(
            rede,
            crate::compose::Rede::Nenhuma | crate::compose::Rede::Interna
        ),
        Relaxed,
    );
    let _ = std::fs::remove_dir_all(
        std::env::temp_dir().join(format!("elfo-portas-{}", arvore::raiz())),
    );
    *PUBLICADAS.lock().expect("portas") = publicadas.to_vec();
    HOST.store(host, Relaxed);
    *IDA.lock().expect("portas") = None;
    *VOLTA.lock().expect("portas") = None;
}

fn arquivo(guest: u16) -> PathBuf {
    pasta().join(format!("g{guest}"))
}

fn real_conhecida(guest: u16) -> Option<u16> {
    if let Some(r) = IDA
        .lock()
        .expect("portas")
        .as_ref()
        .and_then(|m| m.get(&guest))
    {
        return Some(*r);
    }
    let r: u16 = std::fs::read_to_string(arquivo(guest))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    IDA.lock()
        .expect("portas")
        .get_or_insert_with(HashMap::new)
        .insert(guest, r);
    Some(r)
}

/// Porta do host para um `bind` do convidado na porta `guest` (0 = o sistema escolhe).
pub fn para_bind(guest: u16) -> u16 {
    if HOST.load(Relaxed) {
        return guest;
    }
    if let Some(r) = real_conhecida(guest) {
        return r;
    }
    PUBLICADAS
        .lock()
        .expect("portas")
        .iter()
        .find(|(_, g)| *g == guest)
        .map_or(0, |(h, _)| *h)
}

/// O `bind` deu certo: `real` é a porta do host que o convidado enxerga como `guest`.
pub fn registra(guest: u16, real: u16) {
    if HOST.load(Relaxed) || guest == real {
        return;
    }
    if IDA
        .lock()
        .expect("portas")
        .as_ref()
        .and_then(|m| m.get(&guest))
        != Some(&real)
    {
        let _ = std::fs::write(arquivo(guest), real.to_string());
        IDA.lock()
            .expect("portas")
            .get_or_insert_with(HashMap::new)
            .insert(guest, real);
    }
    VOLTA
        .lock()
        .expect("portas")
        .get_or_insert_with(HashMap::new)
        .insert(real, guest);
}

/// Porta do host a procurar quando o convidado conecta na `guest` do próprio contêiner.
pub fn para_conexao(guest: u16) -> u16 {
    if HOST.load(Relaxed) {
        return guest;
    }
    real_conhecida(guest).unwrap_or(guest)
}

/// Porta que o convidado enxerga para uma porta real do host.
pub fn do_real(real: u16) -> u16 {
    VOLTA
        .lock()
        .expect("portas")
        .as_ref()
        .and_then(|m| m.get(&real).copied())
        .unwrap_or(real)
}

/// Rede fechada (`none`, `internal`): só loopback e o endereço não especificado; o resto é
/// `ENETUNREACH`, como numa interface sem rota. Vale para todo connect e sendto, e o convidado
/// não tem outro caminho para a rede: toda syscall passa por aqui.
pub fn permite_destino(h: &[u8]) -> Result<(), i64> {
    if !FECHADA.load(Relaxed) || eh_local(h) {
        return Ok(());
    }
    Err(-101)
}

/// Endereço do próprio contêiner (loopback ou qualquer): só esses passam pela tabela.
pub fn eh_local(h: &[u8]) -> bool {
    match (
        h.len(),
        h.get(..2).map(|f| u16::from_le_bytes([f[0], f[1]])),
    ) {
        (16.., Some(2)) => h[4] == 127 || h[4..8] == [0; 4],
        (28.., Some(23)) => {
            h[8..24] == [0; 16] || h[8..24] == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]
        }
        _ => false,
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    /// The tests share the global tables: one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn ida_e_volta() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        inicia(&[(18080, 80)], crate::compose::Rede::Bridge);
        assert_eq!(para_bind(80), 18080);
        assert_eq!(para_bind(9000), 0);
        registra(80, 18080);
        registra(9000, 51234);
        assert_eq!(para_bind(9000), 51234);
        assert_eq!(para_conexao(9000), 51234);
        assert_eq!(para_conexao(7), 7);
        assert_eq!(do_real(51234), 9000);
        assert_eq!(do_real(1), 1);
        inicia(&[], crate::compose::Rede::Host);
        assert_eq!(para_bind(80), 80);
    }

    #[test]
    fn rede_fechada_recusa_o_que_nao_e_local() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut ext = vec![0u8; 16];
        ext[..2].copy_from_slice(&2u16.to_le_bytes());
        ext[4..8].copy_from_slice(&[8, 8, 8, 8]);
        let mut lo = ext.clone();
        lo[4..8].copy_from_slice(&[127, 0, 0, 1]);
        inicia(&[], crate::compose::Rede::Interna);
        assert_eq!(permite_destino(&ext), Err(-101));
        assert_eq!(permite_destino(&lo), Ok(()));
        inicia(&[], crate::compose::Rede::Bridge);
        assert_eq!(permite_destino(&ext), Ok(()));
    }

    #[test]
    fn so_o_local_passa_pela_tabela() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut h = vec![0u8; 16];
        h[..2].copy_from_slice(&2u16.to_le_bytes());
        h[4..8].copy_from_slice(&[127, 0, 0, 1]);
        assert!(eh_local(&h));
        h[4..8].copy_from_slice(&[8, 8, 8, 8]);
        assert!(!eh_local(&h));
    }
}
