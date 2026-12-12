//! Permissões virtuais dos arquivos do disco: modo, dono e grupo ficam numa tabela do loader,
//! na memória comum da árvore, e não nos atributos estendidos (EA) do NTFS. Criar um EA custa
//! de 15 a 90 µs por arquivo (medido); inserir na tabela custa menos de 1 µs.
//!
//! A chave é a identidade do NTFS (`FileId` + data de criação), que sobrevive a `rename` e é
//! a mesma nos hardlinks; a data de criação evita que um id reaproveitado herde o modo de um
//! arquivo apagado. Só existe registro para o que foge do padrão do Windows (arquivo 0755,
//! diretório 0755, uid e gid 0). Sem registro, vale o EA do WSL, se o arquivo tiver um.
//!
//! Persistência: cada raiz do convidado (a raiz do loader e cada volume) guarda um log de
//! registros fixos de 32 bytes num fluxo alternativo da própria pasta (`<raiz>:elfo.perms`),
//! que não aparece em listagem nenhuma e acompanha o disco. É lido ao registrar a raiz; cada
//! mudança acrescenta um registro (o último vence). Volume sem fluxos alternativos (FAT, alguns
//! compartilhamentos de rede) fica só com a tabela em memória.

use crate::ram::comum::{self, Vetor};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const TEM_MODO: u32 = 1;
pub const TEM_UID: u32 = 2;
pub const TEM_GID: u32 = 4;
const MAGIA: u32 = 0xE1F0;
const TAM: usize = 32;
/// Necessário para abrir um fluxo de um diretório.
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FLUXO: &str = ":elfo.perms";

/// Um registro: o que o convidado definiu para um arquivo.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reg {
    pub id: u64,
    pub criacao: i64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// Bits `TEM_*` na parte baixa; `MAGIA` na alta (valida o registro no log).
    pub flags: u32,
}

impl Reg {
    fn chave(&self) -> (u64, i64) {
        (self.id, self.criacao)
    }
    pub fn tem(&self, bit: u32) -> bool {
        self.flags & bit != 0
    }
    fn para_bytes(&self) -> [u8; TAM] {
        let mut b = [0u8; TAM];
        b[0..8].copy_from_slice(&self.id.to_le_bytes());
        b[8..16].copy_from_slice(&self.criacao.to_le_bytes());
        b[16..20].copy_from_slice(&self.mode.to_le_bytes());
        b[20..24].copy_from_slice(&self.uid.to_le_bytes());
        b[24..28].copy_from_slice(&self.gid.to_le_bytes());
        b[28..32].copy_from_slice(&(self.flags & 0xFFFF | MAGIA << 16).to_le_bytes());
        b
    }
    fn de_bytes(b: &[u8]) -> Option<Reg> {
        let u32_ = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes"));
        let flags = u32_(28);
        (flags >> 16 == MAGIA).then(|| Reg {
            id: u64::from_le_bytes(b[0..8].try_into().expect("8 bytes")),
            criacao: i64::from_le_bytes(b[8..16].try_into().expect("8 bytes")),
            mode: u32_(16),
            uid: u32_(20),
            gid: u32_(24),
            flags: flags & 0xFFFF,
        })
    }
}

fn tabela() -> &'static mut Vetor {
    let p = comum::raiz_das_permissoes();
    // SAFETY: campo do cabeçalho; zero é "ainda não criado". Com a trava tomada.
    unsafe {
        if *p == 0 {
            *p = comum::aloca(size_of::<Vetor>()).expect("memoria comum");
        }
        &mut *(*p as *mut Vetor)
    }
}

fn regs() -> &'static mut [Reg] {
    // SAFETY: o vetor é de `Reg`. Com a trava tomada.
    unsafe { tabela().fatia::<Reg>() }
}

/// Coloca o registro na tabela, trocando o de mesma chave. Com a trava tomada.
fn poe(r: Reg) {
    match regs().binary_search_by_key(&r.chave(), Reg::chave) {
        Ok(i) => regs()[i] = r,
        Err(i) => {
            tabela().insere(i, r).expect("memoria comum");
        }
    }
}

/// O registro de um arquivo, se o convidado definiu algo para ele.
pub fn consulta(id: u64, criacao: i64) -> Option<Reg> {
    // Leitura sem a trava: se ninguém definiu nada, o `stat` não paga nada.
    // SAFETY: campo do cabeçalho, lido de relance.
    if unsafe { comum::raiz_das_permissoes().read_volatile() } == 0 {
        return None;
    }
    let _t = comum::trava();
    let r = regs();
    r.binary_search_by_key(&(id, criacao), Reg::chave)
        .ok()
        .map(|i| r[i])
}

struct Raiz {
    /// Como o loader a conhece (os caminhos resolvidos começam por ela).
    prefixo: PathBuf,
    /// Caminho absoluto do fluxo do log.
    fluxo: PathBuf,
    /// Handle de anexar, deste processo (o handle não vale em outro processo).
    arq: Option<(u32, Option<File>)>,
}

static RAIZES: Mutex<Vec<Raiz>> = Mutex::new(Vec::new());

fn abre_log(fluxo: &Path) -> Option<File> {
    OpenOptions::new()
        .append(true)
        .create(true)
        .custom_flags(BACKUP_SEMANTICS)
        .open(fluxo)
        .ok()
}

/// Registra uma raiz do convidado e carrega o log dela para a tabela.
pub fn registra_raiz(dir: &Path) {
    let Ok(abs) = std::path::absolute(dir) else {
        return;
    };
    let mut fluxo = abs.into_os_string();
    fluxo.push(FLUXO);
    let fluxo = PathBuf::from(fluxo);
    {
        let mut rs = RAIZES.lock().expect("raizes");
        if rs.iter().any(|r| r.prefixo == dir) {
            return;
        }
        rs.push(Raiz {
            prefixo: dir.to_path_buf(),
            fluxo: fluxo.clone(),
            arq: None,
        });
    }
    let mut bytes = Vec::new();
    if let Ok(mut f) = OpenOptions::new()
        .read(true)
        .custom_flags(BACKUP_SEMANTICS)
        .open(&fluxo)
    {
        let _ = f.read_to_end(&mut bytes);
    }
    let lidos = bytes.len() / TAM;
    let _t = comum::trava();
    let mut unicos: Vec<Reg> = Vec::new();
    for c in bytes.chunks_exact(TAM) {
        if let Some(r) = Reg::de_bytes(c) {
            poe(r);
            match unicos.binary_search_by_key(&r.chave(), Reg::chave) {
                Ok(i) => unicos[i] = r,
                Err(i) => unicos.insert(i, r),
            }
        }
    }
    // Muito registro velho no log: reescreve só com o último de cada arquivo.
    if lidos > 4096 && lidos > 4 * unicos.len() {
        let novo: Vec<u8> = unicos.iter().flat_map(Reg::para_bytes).collect();
        if let Ok(mut f) = OpenOptions::new()
            .write(true)
            .truncate(true)
            .custom_flags(BACKUP_SEMANTICS)
            .open(&fluxo)
        {
            let _ = f.write_all(&novo);
        }
    }
}

/// Define modo, dono e/ou grupo do arquivo `path` (de identidade `id`/`criacao`): atualiza a
/// tabela e acrescenta o registro ao log da raiz que contém o caminho.
pub fn define(
    path: &Path,
    id: u64,
    criacao: i64,
    mode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
) {
    let reg = {
        let _t = comum::trava();
        let mut r = match regs().binary_search_by_key(&(id, criacao), Reg::chave) {
            Ok(i) => regs()[i],
            Err(_) => Reg {
                id,
                criacao,
                mode: 0,
                uid: 0,
                gid: 0,
                flags: 0,
            },
        };
        if let Some(m) = mode {
            (r.mode, r.flags) = (m, r.flags | TEM_MODO);
        }
        if let Some(u) = uid {
            (r.uid, r.flags) = (u, r.flags | TEM_UID);
        }
        if let Some(g) = gid {
            (r.gid, r.flags) = (g, r.flags | TEM_GID);
        }
        poe(r);
        r
    };
    let mut rs = RAIZES.lock().expect("raizes");
    // A raiz de prefixo mais longo que contém o caminho.
    let Some(raiz) = rs
        .iter_mut()
        .filter(|r| path.starts_with(&r.prefixo))
        .max_by_key(|r| r.prefixo.components().count())
    else {
        return;
    };
    let eu = std::process::id();
    if raiz.arq.as_ref().is_none_or(|(p, _)| *p != eu) {
        raiz.arq = Some((eu, abre_log(&raiz.fluxo)));
    }
    if let Some((_, Some(f))) = raiz.arq.as_mut() {
        let _ = f.write_all(&reg.para_bytes());
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn registro_vai_e_volta_em_bytes() {
        let r = Reg {
            id: 7,
            criacao: -3,
            mode: 0o100644,
            uid: 1000,
            gid: 100,
            flags: TEM_MODO | TEM_UID,
        };
        assert_eq!(Reg::de_bytes(&r.para_bytes()), Some(r));
        let mut ruim = r.para_bytes();
        ruim[31] = 0;
        assert_eq!(Reg::de_bytes(&ruim), None);
    }
}
