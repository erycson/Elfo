//! Imagem abstrata (degrau 7): rootfs + manifesto num arquivo único.
//!
//! `loader build <rootfs> <compose.yml> -o app.elfo` empacota; `loader run app.elfo [args]` executa.
//! O rootfs da imagem vira a camada do convidado, inteira na memória do loader: o que o
//! convidado escreve nela some na saída. Persistência só por volume (pasta do host).
//!
//! Formato: "ELFOIMG1", manifesto (u32 + texto), número de entradas (u32) e, para cada uma,
//! tipo (u8: 0 dir, 1 arquivo, 2 link), modo (u32), caminho (u16 + bytes), dados (u64 + bytes;
//! para link, o alvo). Inteiros em little-endian.

pub use crate::compose::Manifesto;
use crate::compose::Cache;
use crate::files::{self, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Volume};
use std::fs;
use std::path::{Path, PathBuf};

const MAGIA: &[u8; 8] = b"ELFOIMG1";
const DIR: u8 = 0;
const ARQUIVO: u8 = 1;
const LINK: u8 = 2;

/// Uma entrada do rootfs.
pub struct Entrada {
    tipo: u8,
    mode: u32,
    caminho: String,
    dados: Vec<u8>,
}

/// Imagem lida: manifesto e entradas.
pub struct Imagem {
    pub manifesto: Manifesto,
    entradas: Vec<Entrada>,
}

fn percorre(dir: &Path, guest: &str, out: &mut Vec<Entrada>) -> Result<(), String> {
    let mut nomes: Vec<(String, PathBuf)> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .map(|e| {
            e.map(|e| (files::nome_no_convidado(&e.file_name().to_string_lossy()), e.path()))
                .map_err(|e| format!("{}: {e}", dir.display()))
        })
        .collect::<Result<_, _>>()?;
    nomes.sort();
    for (nome, host) in nomes {
        let caminho = format!("{}/{nome}", guest.trim_end_matches('/'));
        let (mode, alvo) =
            files::info_do_host(&host).map_err(|e| format!("{}: {e}", host.display()))?;
        match mode & S_IFMT {
            S_IFDIR => {
                out.push(Entrada { tipo: DIR, mode, caminho: caminho.clone(), dados: Vec::new() });
                percorre(&host, &caminho, out)?;
            }
            S_IFLNK => out.push(Entrada {
                tipo: LINK,
                mode,
                caminho,
                dados: alvo.unwrap_or_default().into_bytes(),
            }),
            S_IFREG => {
                let dados = fs::read(&host).map_err(|e| format!("{}: {e}", host.display()))?;
                out.push(Entrada { tipo: ARQUIVO, mode, caminho, dados });
            }
            // Dispositivos, FIFOs e soquetes do disco não fazem parte de uma imagem.
            _ => {}
        }
    }
    Ok(())
}

/// Empacota `rootfs` e o manifesto (texto) num arquivo de imagem.
pub fn build(rootfs: &Path, manifesto: &str, saida: &Path) -> Result<usize, String> {
    crate::compose::parse(manifesto)?;
    if !rootfs.is_dir() {
        return Err(format!("{} nao e uma pasta", rootfs.display()));
    }
    let mut entradas = Vec::new();
    percorre(rootfs, "/", &mut entradas)?;
    let mut b = Vec::new();
    b.extend_from_slice(MAGIA);
    b.extend_from_slice(&(manifesto.len() as u32).to_le_bytes());
    b.extend_from_slice(manifesto.as_bytes());
    b.extend_from_slice(&(entradas.len() as u32).to_le_bytes());
    for e in &entradas {
        b.push(e.tipo);
        b.extend_from_slice(&e.mode.to_le_bytes());
        let c = u16::try_from(e.caminho.len()).map_err(|_| format!("caminho longo: {}", e.caminho))?;
        b.extend_from_slice(&c.to_le_bytes());
        b.extend_from_slice(e.caminho.as_bytes());
        b.extend_from_slice(&(e.dados.len() as u64).to_le_bytes());
        b.extend_from_slice(&e.dados);
    }
    fs::write(saida, &b).map_err(|e| format!("{}: {e}", saida.display()))?;
    Ok(entradas.len())
}

struct Leitor<'a>(&'a [u8]);

impl<'a> Leitor<'a> {
    fn pega(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err("imagem truncada".to_string());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.pega(2)?.try_into().expect("2 bytes")))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.pega(4)?.try_into().expect("4 bytes")))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.pega(8)?.try_into().expect("8 bytes")))
    }
}

/// Lê um arquivo de imagem.
pub fn le(caminho: &Path) -> Result<Imagem, String> {
    let bytes = fs::read(caminho).map_err(|e| format!("{}: {e}", caminho.display()))?;
    let mut l = Leitor(&bytes);
    if l.pega(8).map_err(|_| "nao e uma imagem do Elfo".to_string())? != MAGIA {
        return Err("nao e uma imagem do Elfo".to_string());
    }
    let n = l.u32()? as usize;
    let texto = std::str::from_utf8(l.pega(n)?).map_err(|_| "manifesto invalido".to_string())?;
    let manifesto = crate::compose::parse(texto)?;
    let total = l.u32()? as usize;
    let mut entradas = Vec::with_capacity(total.min(1 << 16));
    for _ in 0..total {
        let tipo = l.pega(1)?[0];
        let mode = l.u32()?;
        let c = usize::from(l.u16()?);
        let caminho = String::from_utf8(l.pega(c)?.to_vec()).map_err(|_| "caminho invalido")?;
        let d = l.u64()? as usize;
        let dados = l.pega(d)?.to_vec();
        if tipo > LINK {
            return Err("entrada de tipo desconhecido".to_string());
        }
        entradas.push(Entrada { tipo, mode, caminho, dados });
    }
    Ok(Imagem { manifesto, entradas })
}

impl Imagem {
    /// Monta a camada: volumes e rootfs, na tabela de arquivos já iniciada em RAM.
    pub fn monta(&self) -> Result<(), String> {
        let volumes = self
            .manifesto
            .volumes
            .iter()
            .map(|v| {
                let host = std::path::absolute(&v.host)
                    .map_err(|e| format!("volume {}: {e}", v.guest))?;
                Ok(Volume { guest: v.guest.clone(), host, somente_leitura: v.somente_leitura })
            })
            .collect::<Result<Vec<_>, String>>()?;
        for e in &self.entradas {
            match e.tipo {
                DIR => files::semeia(&e.caminho, e.mode, &[], None)?,
                LINK => {
                    let alvo = String::from_utf8_lossy(&e.dados);
                    files::semeia(&e.caminho, S_IFLNK | (e.mode & 0o7777), &[], Some(&alvo))?;
                }
                _ => files::semeia(&e.caminho, e.mode, &e.dados, None)?,
            }
        }
        for v in &self.manifesto.volumes {
            if v.cache != Cache::Direct {
                eprintln!("[loader] aviso: volume {}: cache ainda nao implementado; gravando direto", v.guest);
            }
        }
        for t in &self.manifesto.tmpfs {
            files::semeia(t, S_IFDIR | 0o1777, &[], None)?;
        }
        files::monta_volumes(volumes)
    }
}
