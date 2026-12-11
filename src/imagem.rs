//! Imagem abstrata (degrau 7): rootfs + manifesto num arquivo único.
//!
//! `loader build <rootfs> <manifesto> -o app.elfo` empacota; `loader run app.elfo [args]` executa.
//! O rootfs da imagem vira a camada do convidado, inteira na memória do loader: o que o
//! convidado escreve nela some na saída. Persistência só por volume (pasta do host).
//!
//! Formato: "ELFOIMG1", manifesto (u32 + texto), número de entradas (u32) e, para cada uma,
//! tipo (u8: 0 dir, 1 arquivo, 2 link), modo (u32), caminho (u16 + bytes), dados (u64 + bytes;
//! para link, o alvo). Inteiros em little-endian.

use crate::files::{self, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Volume};
use std::fs;
use std::path::{Path, PathBuf};

const MAGIA: &[u8; 8] = b"ELFOIMG1";
const DIR: u8 = 0;
const ARQUIVO: u8 = 1;
const LINK: u8 = 2;

/// Parâmetros da execução, vindos do manifesto.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Manifesto {
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    pub workdir: String,
    pub env: Vec<(String, String)>,
    pub volumes: Vec<VolumeDecl>,
    /// Limite de memória comprometida por processo, em bytes.
    pub memoria: Option<u64>,
    /// Máximo de processos simultâneos.
    pub processos: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VolumeDecl {
    pub guest: String,
    pub host: String,
    pub somente_leitura: bool,
}

/// Divide por espaços; aspas duplas agrupam (a barra invertida é literal, por causa do Windows).
fn palavras(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut atual = String::new();
    let mut tem = false;
    let mut aspas = false;
    for c in s.chars() {
        match c {
            '"' => {
                aspas = !aspas;
                tem = true;
            }
            c if c.is_whitespace() && !aspas => {
                if tem {
                    out.push(std::mem::take(&mut atual));
                    tem = false;
                }
            }
            c => {
                atual.push(c);
                tem = true;
            }
        }
    }
    if aspas {
        return Err("aspas sem fechar".to_string());
    }
    if tem {
        out.push(atual);
    }
    Ok(out)
}

fn tamanho(s: &str) -> Result<u64, String> {
    let s = s.trim().to_ascii_lowercase();
    let (num, mult) = match s.chars().last() {
        Some('k') => (&s[..s.len() - 1], 1u64 << 10),
        Some('m') => (&s[..s.len() - 1], 1 << 20),
        Some('g') => (&s[..s.len() - 1], 1 << 30),
        _ => (s.as_str(), 1),
    };
    num.trim()
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("tamanho invalido: {s}"))
}

impl Manifesto {
    /// Lê o manifesto: uma `chave = valor` por linha; `#` começa comentário.
    pub fn parse(texto: &str) -> Result<Manifesto, String> {
        let mut m = Manifesto { workdir: "/".to_string(), ..Manifesto::default() };
        for (i, linha) in texto.lines().enumerate() {
            let erro = |e: String| format!("manifesto, linha {}: {e}", i + 1);
            let linha = linha.trim();
            if linha.is_empty() || linha.starts_with('#') {
                continue;
            }
            let (chave, valor) = linha
                .split_once('=')
                .map(|(k, v)| (k.trim(), v.trim()))
                .ok_or_else(|| erro("esperava chave = valor".to_string()))?;
            match chave {
                "entrypoint" => m.entrypoint = palavras(valor).map_err(erro)?,
                "cmd" => m.cmd = palavras(valor).map_err(erro)?,
                "workdir" => {
                    if !valor.starts_with('/') {
                        return Err(erro("workdir precisa ser absoluto".to_string()));
                    }
                    m.workdir = valor.to_string();
                }
                "user" => {
                    // O convidado é sempre root: um só usuário no loader.
                    if !matches!(valor, "root" | "0" | "0:0" | "root:root") {
                        return Err(erro(format!("user {valor}: so root e suportado")));
                    }
                }
                "env" => {
                    let (k, v) = valor
                        .split_once('=')
                        .filter(|(k, _)| !k.trim().is_empty())
                        .ok_or_else(|| erro("env precisa ser NOME=valor".to_string()))?;
                    m.env.push((k.trim().to_string(), v.to_string()));
                }
                "volume" => {
                    let p = palavras(valor).map_err(erro)?;
                    let ro = match p.as_slice() {
                        [_, _] => false,
                        [_, _, f] if f == "ro" => true,
                        [_, _, f] if f == "rw" => false,
                        _ => return Err(erro("volume = /caminho pasta-do-host [ro|rw]".into())),
                    };
                    if !p[0].starts_with('/') {
                        return Err(erro("o caminho do volume precisa ser absoluto".to_string()));
                    }
                    m.volumes.push(VolumeDecl {
                        guest: p[0].clone(),
                        host: p[1].clone(),
                        somente_leitura: ro,
                    });
                }
                "limit.memory" => m.memoria = Some(tamanho(valor).map_err(erro)?),
                "limit.processes" => {
                    m.processos = Some(
                        valor
                            .parse::<u32>()
                            .ok()
                            .filter(|&n| n > 0)
                            .ok_or_else(|| erro(format!("numero invalido: {valor}")))?,
                    );
                }
                outra => return Err(erro(format!("chave desconhecida: {outra}"))),
            }
        }
        if m.entrypoint.is_empty() && m.cmd.is_empty() {
            return Err("manifesto: defina entrypoint ou cmd".to_string());
        }
        Ok(m)
    }

    /// O que executar: entrypoint seguido dos argumentos dados, ou do `cmd` se não houver.
    pub fn argv(&self, extra: &[String]) -> Vec<String> {
        let mut v = self.entrypoint.clone();
        v.extend(if extra.is_empty() { self.cmd.clone() } else { extra.to_vec() });
        v
    }
}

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
    Manifesto::parse(manifesto)?;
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
    let manifesto = Manifesto::parse(texto)?;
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
        files::monta_volumes(volumes)
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn manifesto_completo() {
        let m = Manifesto::parse(
            "# app\nentrypoint = /bin/app --x\ncmd = a \"b c\"\nworkdir = /srv\nuser = root\n\
             env = A=1\nenv = B=dois=2\nvolume = /dados \"C:\\meus dados\" ro\nvolume = /out out\n\
             limit.memory = 512m\nlimit.processes = 8\n",
        )
        .unwrap();
        assert_eq!(m.entrypoint, ["/bin/app", "--x"]);
        assert_eq!(m.cmd, ["a", "b c"]);
        assert_eq!(m.workdir, "/srv");
        assert_eq!(m.env, [("A".into(), "1".into()), ("B".into(), "dois=2".into())]);
        assert_eq!(m.volumes[0].host, "C:\\meus dados");
        assert!(m.volumes[0].somente_leitura && !m.volumes[1].somente_leitura);
        assert_eq!(m.memoria, Some(512 << 20));
        assert_eq!(m.processos, Some(8));
        assert_eq!(m.argv(&[]), ["/bin/app", "--x", "a", "b c"]);
        assert_eq!(m.argv(&["z".into()]), ["/bin/app", "--x", "z"]);
    }

    #[test]
    fn manifesto_recusa_erros() {
        for ruim in [
            "cmd = /bin/x\nuser = nobody",
            "cmd = /bin/x\nwho = 1",
            "cmd = /bin/x\nworkdir = rel",
            "cmd = /bin/x\nvolume = /a",
            "cmd = /bin/x\nlimit.memory = 0",
            "cmd = \"aberta",
            "env = A=1",
        ] {
            assert!(Manifesto::parse(ruim).is_err(), "{ruim}");
        }
    }
}
