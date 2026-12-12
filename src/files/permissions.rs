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
//! registros fixos de 32 bytes num fluxo alternativo da própria pasta (`<root>:elfo.perms`),
//! que não aparece em listagem nenhuma e acompanha o disco. É lido ao registrar a raiz; cada
//! mudança acrescenta um registro (o último vence). Volume sem fluxos alternativos (FAT, alguns
//! compartilhamentos de rede) fica só com a tabela em memória.

use crate::hostfs::Open as OpenOptions;
use crate::ram::common::{self, Vector};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const HAS_MODE: u32 = 1;
pub const HAS_UID: u32 = 2;
pub const HAS_GID: u32 = 4;
const MAGIC: u32 = 0xE1F0;
const SIZE: usize = 32;
/// Necessário para abrir um fluxo de um diretório.
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const STREAM: &str = ":elfo.perms";

/// Um registro: o que o convidado definiu para um arquivo.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reg {
    pub id: u64,
    pub creation: i64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// Bits `TEM_*` na parte baixa; `MAGIC` na alta (valida o registro no log).
    pub flags: u32,
}

impl Reg {
    fn key(&self) -> (u64, i64) {
        (self.id, self.creation)
    }
    pub fn has(&self, bit: u32) -> bool {
        self.flags & bit != 0
    }
    fn para_bytes(&self) -> [u8; SIZE] {
        let mut b = [0u8; SIZE];
        b[0..8].copy_from_slice(&self.id.to_le_bytes());
        b[8..16].copy_from_slice(&self.creation.to_le_bytes());
        b[16..20].copy_from_slice(&self.mode.to_le_bytes());
        b[20..24].copy_from_slice(&self.uid.to_le_bytes());
        b[24..28].copy_from_slice(&self.gid.to_le_bytes());
        b[28..32].copy_from_slice(&(self.flags & 0xFFFF | MAGIC << 16).to_le_bytes());
        b
    }
    fn from_bytes(b: &[u8]) -> Option<Reg> {
        let u32_ = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes"));
        let flags = u32_(28);
        (flags >> 16 == MAGIC).then(|| Reg {
            id: u64::from_le_bytes(b[0..8].try_into().expect("8 bytes")),
            creation: i64::from_le_bytes(b[8..16].try_into().expect("8 bytes")),
            mode: u32_(16),
            uid: u32_(20),
            gid: u32_(24),
            flags: flags & 0xFFFF,
        })
    }
}

fn table() -> &'static mut Vector {
    let p = common::permissions_root();
    // SAFETY: campo do cabeçalho; zero é "ainda não criado". Com a trava tomada.
    unsafe {
        if *p == 0 {
            *p = common::allocate(size_of::<Vector>()).expect("memoria comum");
        }
        &mut *(*p as *mut Vector)
    }
}

fn regs() -> &'static mut [Reg] {
    // SAFETY: o vetor é de `Reg`. Com a trava tomada.
    unsafe { table().slice::<Reg>() }
}

/// Coloca o registro na tabela, trocando o de mesma chave. Com a trava tomada.
fn put(r: Reg) {
    match regs().binary_search_by_key(&r.key(), Reg::key) {
        Ok(i) => regs()[i] = r,
        Err(i) => {
            table().insert(i, r).expect("memoria comum");
        }
    }
}

/// O registro de um arquivo, se o convidado definiu algo para ele.
pub fn query(id: u64, creation: i64) -> Option<Reg> {
    // Leitura sem a trava: se ninguém definiu nada, o `stat` não paga nada.
    // SAFETY: campo do cabeçalho, lido de relance.
    if unsafe { common::permissions_root().read_volatile() } == 0 {
        return None;
    }
    let _t = common::lock();
    let r = regs();
    r.binary_search_by_key(&(id, creation), Reg::key)
        .ok()
        .map(|i| r[i])
}

struct Root {
    /// Como o loader a conhece (os caminhos resolvidos começam por ela).
    prefix: PathBuf,
    /// Caminho absoluto do fluxo do log.
    stream: PathBuf,
    /// Handle de anexar, deste processo (o handle não vale em outro processo).
    file: Option<(u32, Option<File>)>,
}

static ROOTS: Mutex<Vec<Root>> = Mutex::new(Vec::new());

fn open_log(stream: &Path) -> Option<File> {
    OpenOptions::new()
        .append(true)
        .create(true)
        .custom_flags(BACKUP_SEMANTICS)
        .open(stream)
        .ok()
}

/// Registra uma raiz do convidado e carrega o log dela para a tabela.
pub fn register_root(dir: &Path) {
    let Ok(abs) = std::path::absolute(dir) else {
        return;
    };
    let mut stream = abs.into_os_string();
    stream.push(STREAM);
    let stream = PathBuf::from(stream);
    {
        let mut rs = ROOTS.lock().expect("raizes");
        if rs.iter().any(|r| r.prefix == dir) {
            return;
        }
        rs.push(Root {
            prefix: dir.to_path_buf(),
            stream: stream.clone(),
            file: None,
        });
    }
    let mut bytes = Vec::new();
    if let Ok(mut f) = OpenOptions::new()
        .read(true)
        .custom_flags(BACKUP_SEMANTICS)
        .open(&stream)
    {
        let _ = f.read_to_end(&mut bytes);
    }
    let read = bytes.len() / SIZE;
    let _t = common::lock();
    let mut unique: Vec<Reg> = Vec::new();
    for c in bytes.chunks_exact(SIZE) {
        if let Some(r) = Reg::from_bytes(c) {
            put(r);
            match unique.binary_search_by_key(&r.key(), Reg::key) {
                Ok(i) => unique[i] = r,
                Err(i) => unique.insert(i, r),
            }
        }
    }
    // Muito registro velho no log: reescreve só com o último de cada arquivo.
    if read > 4096 && read > 4 * unique.len() {
        let new: Vec<u8> = unique.iter().flat_map(Reg::para_bytes).collect();
        if let Ok(mut f) = OpenOptions::new()
            .write(true)
            .truncate(true)
            .custom_flags(BACKUP_SEMANTICS)
            .open(&stream)
        {
            let _ = f.write_all(&new);
        }
    }
}

/// Define modo, dono e/ou grupo do arquivo `path` (de identidade `id`/`creation`): atualiza a
/// tabela e acrescenta o registro ao log da raiz que contém o caminho.
pub fn define(
    path: &Path,
    id: u64,
    creation: i64,
    mode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
) {
    let reg = {
        let _t = common::lock();
        let mut r = match regs().binary_search_by_key(&(id, creation), Reg::key) {
            Ok(i) => regs()[i],
            Err(_) => Reg {
                id,
                creation,
                mode: 0,
                uid: 0,
                gid: 0,
                flags: 0,
            },
        };
        if let Some(m) = mode {
            (r.mode, r.flags) = (m, r.flags | HAS_MODE);
        }
        if let Some(u) = uid {
            (r.uid, r.flags) = (u, r.flags | HAS_UID);
        }
        if let Some(g) = gid {
            (r.gid, r.flags) = (g, r.flags | HAS_GID);
        }
        put(r);
        r
    };
    let mut rs = ROOTS.lock().expect("raizes");
    // A raiz de prefixo mais longo que contém o caminho.
    let Some(root) = rs
        .iter_mut()
        .filter(|r| path.starts_with(&r.prefix))
        .max_by_key(|r| r.prefix.components().count())
    else {
        return;
    };
    let self_pid = std::process::id();
    if root.file.as_ref().is_none_or(|(p, _)| *p != self_pid) {
        root.file = Some((self_pid, open_log(&root.stream)));
    }
    if let Some((_, Some(f))) = root.file.as_mut() {
        let _ = f.write_all(&reg.para_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_round_trips_in_bytes() {
        let r = Reg {
            id: 7,
            creation: -3,
            mode: 0o100644,
            uid: 1000,
            gid: 100,
            flags: HAS_MODE | HAS_UID,
        };
        assert_eq!(Reg::from_bytes(&r.para_bytes()), Some(r));
        let mut bad = r.para_bytes();
        bad[31] = 0;
        assert_eq!(Reg::from_bytes(&bad), None);
    }
}
