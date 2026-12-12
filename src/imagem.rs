//! Imagem OCI em arquivo único (degrau 7).
//!
//! `loader build <rootfs> <compose.yml> -o app.tar` empacota; `loader run app.tar [-f compose.yml]
//! [args]` executa. O arquivo é um contêiner de imagem OCI (um tar com `oci-layout`, `index.json`
//! e `blobs/sha256/*`) com uma só camada sem compressão, mais o `manifest.json` do `docker save`.
//! `run` também lê imagens do `docker save` e do layout OCI de várias camadas (inclusive as
//! distroless), com os marcadores de remoção (`.wh.*`). Camada comprimida (gzip) ainda não.
//!
//! A imagem leva só o que o programa é: o rootfs e `Entrypoint`, `Cmd`, `Env`, `WorkingDir`,
//! `User`. Volumes, limites e portas vêm do Compose que se passa a `run`, como no Docker. Ao
//! executar, o rootfs vira a camada do convidado, inteira na memória do loader: o que o convidado
//! escreve nela some na saída. Persistência só por volume (pasta do host).

use crate::compose::{Manifesto, VolumeDecl};
use crate::files::{self, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Volume};
use crate::json::{self, J};
use crate::sha256;
use crate::tar::{self, Item};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const TIPO_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const TIPO_MANIFESTO: &str = "application/vnd.oci.image.manifest.v1+json";
const TIPO_CAMADA: &str = "application/vnd.oci.image.layer.v1.tar";

/// O que a imagem diz sobre como executar o programa (a configuração OCI).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Config {
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    pub env: Vec<(String, String)>,
    pub workdir: String,
    pub user: String,
    pub saude: Option<crate::saude::Saude>,
}

/// Uma entrada do rootfs, já resolvida (sem camadas).
#[derive(Debug, Clone, PartialEq)]
pub struct No {
    /// Caminho absoluto no convidado (`/bin/app`).
    pub caminho: String,
    /// Modo com o tipo (`S_IFREG`, `S_IFDIR`, `S_IFLNK`).
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// Conteúdo do arquivo; para link, o alvo.
    pub dados: Vec<u8>,
}

pub struct Imagem {
    pub config: Config,
    pub entradas: Vec<No>,
}

/// Normaliza um caminho de tar para `/a/b`. `None` para a raiz; erro se sair dela (`..`).
fn normaliza(c: &str) -> Result<Option<String>, String> {
    let mut out = String::new();
    for p in c.split('/') {
        match p {
            "" | "." => {}
            ".." => return Err(format!("caminho invalido na imagem: {c}")),
            p => {
                out.push('/');
                out.push_str(p);
            }
        }
    }
    Ok((!out.is_empty()).then_some(out))
}

/// Entradas do rootfs de uma pasta do host, em ordem.
fn percorre(dir: &Path, guest: &str, out: &mut Vec<No>) -> Result<(), String> {
    let mut nomes: Vec<(String, PathBuf)> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .map(|e| {
            e.map(|e| {
                (
                    files::nome_no_convidado(&e.file_name().to_string_lossy()),
                    e.path(),
                )
            })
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
                out.push(No {
                    caminho: caminho.clone(),
                    mode,
                    uid: 0,
                    gid: 0,
                    dados: Vec::new(),
                });
                percorre(&host, &caminho, out)?;
            }
            S_IFLNK => out.push(No {
                caminho,
                mode,
                uid: 0,
                gid: 0,
                dados: alvo.unwrap_or_default().into_bytes(),
            }),
            S_IFREG => {
                let dados = fs::read(&host).map_err(|e| format!("{}: {e}", host.display()))?;
                out.push(No {
                    caminho,
                    mode,
                    uid: 0,
                    gid: 0,
                    dados,
                });
            }
            // Dispositivos, FIFOs e soquetes do disco não fazem parte de uma imagem.
            _ => {}
        }
    }
    Ok(())
}

fn digest(dados: &[u8]) -> String {
    sha256::hex(dados)
}

/// Empacota os nós numa camada tar (sem compressão).
pub fn camada_de(nos: &[No]) -> Vec<u8> {
    let mut camada = tar::Escritor::default();
    for n in nos {
        let (tipo, nome, alvo, dados) = match n.mode & S_IFMT {
            S_IFDIR => (
                tar::DIR,
                format!("{}/", &n.caminho[1..]),
                String::new(),
                Vec::new(),
            ),
            S_IFLNK => (
                tar::LINK,
                n.caminho[1..].to_string(),
                String::from_utf8_lossy(&n.dados).into_owned(),
                Vec::new(),
            ),
            _ => (
                tar::ARQUIVO,
                n.caminho[1..].to_string(),
                String::new(),
                n.dados.clone(),
            ),
        };
        camada.escreve(&Item {
            caminho: nome,
            tipo,
            mode: n.mode & 0o7777,
            uid: n.uid,
            gid: n.gid,
            alvo,
            dados,
        });
    }
    camada.fecha()
}

/// A imagem OCI (e do `docker save`) com uma só camada; `nome` entra como `RepoTags`.
pub fn empacota(camada: &[u8], cfg: &Config, nome: Option<&str>) -> Vec<u8> {
    let camada_hex = digest(camada);

    let env: Vec<String> = cfg.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let config = format!(
        "{{\"architecture\":\"amd64\",\"os\":\"linux\",\"config\":{{\"Entrypoint\":{},\"Cmd\":{},\"Env\":{},\"WorkingDir\":{},\"User\":{}{}}},\"rootfs\":{{\"type\":\"layers\",\"diff_ids\":[\"sha256:{camada_hex}\"]}},\"history\":[{{\"created_by\":\"elfo build\"}}]}}",
        json::lista_de_textos(&cfg.entrypoint),
        json::lista_de_textos(&cfg.cmd),
        json::lista_de_textos(&env),
        json::aspas(&cfg.workdir),
        json::aspas(&cfg.user),
        cfg.saude.as_ref().map_or_else(String::new, |s| format!(
            ",\"Healthcheck\":{{\"Test\":{},\"Interval\":{},\"Timeout\":{},\"StartPeriod\":{},\"Retries\":{}}}",
            json::lista_de_textos(&[vec!["CMD".to_string()], s.teste.clone()].concat()),
            s.intervalo.as_nanos(),
            s.tempo.as_nanos(),
            s.inicio.as_nanos(),
            s.tentativas
        )),
    );
    let config_hex = digest(config.as_bytes());
    let manifesto = format!(
        "{{\"schemaVersion\":2,\"mediaType\":\"{TIPO_MANIFESTO}\",\"config\":{{\"mediaType\":\"{TIPO_CONFIG}\",\"digest\":\"sha256:{config_hex}\",\"size\":{}}},\"layers\":[{{\"mediaType\":\"{TIPO_CAMADA}\",\"digest\":\"sha256:{camada_hex}\",\"size\":{}}}]}}",
        config.len(),
        camada.len()
    );
    let manifesto_hex = digest(manifesto.as_bytes());
    let indice = format!(
        "{{\"schemaVersion\":2,\"manifests\":[{{\"mediaType\":\"{TIPO_MANIFESTO}\",\"digest\":\"sha256:{manifesto_hex}\",\"size\":{}}}]}}",
        manifesto.len()
    );
    // Formato do `docker save`: manifest.json aponta a configuração e as camadas.
    let tags = nome.map_or_else(|| "null".to_string(), |n| format!("[{}]", json::aspas(n)));
    let docker = format!(
        "[{{\"Config\":\"blobs/sha256/{config_hex}\",\"RepoTags\":{tags},\"Layers\":[\"blobs/sha256/{camada_hex}\"]}}]"
    );

    let mut tarball = tar::Escritor::default();
    let mut poe = |nome: String, dados: &[u8]| {
        tarball.escreve(&Item {
            caminho: nome,
            tipo: tar::ARQUIVO,
            mode: 0o644,
            dados: dados.to_vec(),
            ..Item::default()
        });
    };
    poe("oci-layout".into(), b"{\"imageLayoutVersion\":\"1.0.0\"}");
    poe("index.json".into(), indice.as_bytes());
    poe("manifest.json".into(), docker.as_bytes());
    poe(format!("blobs/sha256/{config_hex}"), config.as_bytes());
    poe(
        format!("blobs/sha256/{manifesto_hex}"),
        manifesto.as_bytes(),
    );
    poe(format!("blobs/sha256/{camada_hex}"), camada);
    tarball.fecha()
}

/// Empacota `rootfs` numa imagem OCI; `Entrypoint`, `Cmd`, `Env`, `WorkingDir` e `User` vêm do
/// serviço do Compose. Devolve quantas entradas a camada tem.
pub fn build(rootfs: &Path, compose: &str, saida: &Path) -> Result<usize, String> {
    let m = crate::compose::parse(compose)?;
    if m.entrypoint.is_empty() && m.cmd.is_empty() {
        return Err("o Compose do build precisa de entrypoint ou command".to_string());
    }
    if !rootfs.is_dir() {
        return Err(format!("{} nao e uma pasta", rootfs.display()));
    }
    let mut nos = Vec::new();
    percorre(rootfs, "/", &mut nos)?;

    let camada = camada_de(&nos);
    let cfg = Config {
        entrypoint: m.entrypoint.clone(),
        cmd: m.cmd.clone(),
        env: m.env.clone(),
        workdir: m.workdir.clone(),
        user: m.user.clone(),
        saude: if m.saude_off { None } else { m.saude.clone() },
    };
    let tarball = empacota(&camada, &cfg, None);
    fs::write(saida, &tarball).map_err(|e| format!("{}: {e}", saida.display()))?;
    Ok(nos.len())
}

/// Procura um blob pelo digest (`sha256:...`) e confere o conteúdo contra ele.
fn blob<'a>(arquivos: &'a BTreeMap<String, Vec<u8>>, dig: &str) -> Result<&'a [u8], String> {
    let hex = dig
        .strip_prefix("sha256:")
        .ok_or_else(|| format!("digest nao suportado: {dig}"))?;
    let dados = arquivos
        .get(&format!("blobs/sha256/{hex}"))
        .ok_or_else(|| format!("falta o blob {dig}"))?;
    if digest(dados) != hex {
        return Err(format!("o blob {dig} esta corrompido (digest nao confere)"));
    }
    Ok(dados)
}

fn le_json(dados: &[u8], o: &str) -> Result<J, String> {
    let t = std::str::from_utf8(dados).map_err(|_| format!("{o}: nao e UTF-8"))?;
    json::parse(t).map_err(|e| format!("{o}: {e}"))
}

fn config_de(j: &J) -> Config {
    let c = j.get("config").or_else(|| j.get("Config"));
    let Some(c) = c else {
        return Config::default();
    };
    let env = c
        .textos("Env")
        .into_iter()
        .filter_map(|e| {
            e.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    Config {
        entrypoint: c.textos("Entrypoint"),
        cmd: c.textos("Cmd"),
        env,
        workdir: c
            .get("WorkingDir")
            .and_then(J::texto)
            .unwrap_or("")
            .to_string(),
        user: c.get("User").and_then(J::texto).unwrap_or("").to_string(),
        saude: saude_da_imagem(c),
    }
}

/// `Healthcheck` da configuração OCI (durações em nanossegundos; 0 vale o padrão do Docker).
fn saude_da_imagem(c: &J) -> Option<crate::saude::Saude> {
    let h = c.get("Healthcheck")?;
    let teste = crate::saude::Saude::teste_de(&h.textos("Test")).ok()??;
    let mut s = crate::saude::Saude::novo(teste);
    let ns = |k: &str, padrao: std::time::Duration| {
        h.get(k)
            .and_then(J::numero)
            .filter(|&n| n > 0.0)
            .map_or(padrao, |n| std::time::Duration::from_nanos(n as u64))
    };
    s.intervalo = ns("Interval", s.intervalo);
    s.tempo = ns("Timeout", s.tempo);
    s.inicio = h
        .get("StartPeriod")
        .and_then(J::numero)
        .map_or(s.inicio, |n| std::time::Duration::from_nanos(n as u64));
    if let Some(n) = h.get("Retries").and_then(J::numero).filter(|&n| n > 0.0) {
        s.tentativas = n as u32;
    }
    Some(s)
}

/// Aplica uma camada sobre o que já existe: entradas novas substituem, `.wh.nome` remove e
/// `.wh..wh..opq` esvazia a pasta (só o que veio de camadas anteriores).
pub fn aplica_camada(itens: &[Item], mapa: &mut BTreeMap<String, No>) -> Result<(), String> {
    let remove_sob = |mapa: &mut BTreeMap<String, No>, c: &str| {
        let prefixo = format!("{c}/");
        mapa.retain(|k, _| k != c && !k.starts_with(&prefixo));
    };
    for i in itens {
        let Some(caminho) = normaliza(&i.caminho)? else {
            continue;
        };
        let (pai, nome) = caminho.rsplit_once('/').unwrap_or(("", &caminho));
        if nome == ".wh..wh..opq" {
            let prefixo = format!("{pai}/");
            mapa.retain(|k, _| !k.starts_with(&prefixo));
            continue;
        }
        if let Some(alvo) = nome.strip_prefix(".wh.") {
            remove_sob(mapa, &format!("{pai}/{alvo}"));
            continue;
        }
        let perm = i.mode & 0o7777;
        let no = match i.tipo {
            tar::DIR => No {
                caminho: caminho.clone(),
                mode: S_IFDIR | perm,
                uid: i.uid,
                gid: i.gid,
                dados: Vec::new(),
            },
            tar::LINK => No {
                caminho: caminho.clone(),
                mode: S_IFLNK | 0o777,
                uid: i.uid,
                gid: i.gid,
                dados: i.alvo.clone().into_bytes(),
            },
            tar::HARDLINK => {
                let origem = normaliza(&i.alvo)?.and_then(|a| mapa.get(&a).cloned());
                let Some(o) = origem else {
                    return Err(format!("hardlink {caminho}: alvo {} nao existe", i.alvo));
                };
                No {
                    caminho: caminho.clone(),
                    ..o
                }
            }
            tar::ARQUIVO => No {
                caminho: caminho.clone(),
                mode: S_IFREG | perm,
                uid: i.uid,
                gid: i.gid,
                dados: i.dados.clone(),
            },
            // Dispositivos e FIFOs: não existem numa imagem sem privilégio.
            _ => continue,
        };
        // Um diretório que substitui outra coisa (ou o contrário) leva embora o que havia embaixo.
        if mapa
            .get(&caminho)
            .is_some_and(|o| o.mode & S_IFMT != S_IFDIR)
            || no.mode & S_IFMT != S_IFDIR
        {
            remove_sob(mapa, &caminho);
        }
        mapa.insert(caminho, no);
    }
    Ok(())
}

fn eh_linux_amd64(m: &J) -> bool {
    m.get("platform").is_some_and(|p| {
        p.get("os").and_then(J::texto) == Some("linux")
            && p.get("architecture").and_then(J::texto) == Some("amd64")
    })
}

/// O digest do manifesto que serve a linux/amd64 num índice (ou o único, sem `platform`).
fn escolhe_manifesto(indice: &J) -> Result<String, String> {
    let ms = indice.get("manifests").map(J::lista).unwrap_or_default();
    ms.iter()
        .find(|m| eh_linux_amd64(m))
        .or_else(|| ms.iter().find(|m| m.get("platform").is_none()))
        .and_then(|m| m.get("digest").and_then(J::texto))
        .map(str::to_string)
        .ok_or_else(|| "nenhum manifesto linux/amd64 na imagem".to_string())
}

/// Configuração e camadas (cada uma sem compressão), de um tar OCI ou do `docker save`.
/// Camada em gzip ou zstd vira tar; tar puro passa como está (o formato vem dos primeiros bytes).
pub fn descomprime(dados: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut saida = Vec::new();
    if dados.starts_with(&[0x1f, 0x8b]) {
        flate2::read::MultiGzDecoder::new(dados)
            .read_to_end(&mut saida)
            .map_err(|e| format!("gzip: {e}"))?;
    } else if dados.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        ruzstd::decoding::StreamingDecoder::new(dados)
            .map_err(|e| format!("zstd: {e}"))?
            .read_to_end(&mut saida)
            .map_err(|e| format!("zstd: {e}"))?;
    } else {
        return Ok(dados.to_vec());
    }
    Ok(saida)
}

fn partes(arquivos: &BTreeMap<String, Vec<u8>>) -> Result<(Vec<u8>, Vec<Vec<u8>>), String> {
    if let Some(idx) = arquivos.get("index.json") {
        let mut dig = escolhe_manifesto(&le_json(idx, "index.json")?)?;
        // Um índice pode apontar para outro (multi-arquitetura): desce até achar o manifesto.
        let m = loop {
            let j = le_json(blob(arquivos, &dig)?, "manifesto")?;
            if j.get("config").is_some() {
                break j;
            }
            dig = escolhe_manifesto(&j)?;
        };
        let cfg = blob(
            arquivos,
            m.get("config")
                .and_then(|c| c.get("digest"))
                .and_then(J::texto)
                .ok_or("manifesto sem config")?,
        )?
        .to_vec();
        let mut camadas = Vec::new();
        for l in m.get("layers").map(J::lista).unwrap_or_default() {
            let d = l
                .get("digest")
                .and_then(J::texto)
                .ok_or("camada sem digest")?;
            let dados = blob(arquivos, d)?;
            let tipo = l.get("mediaType").and_then(J::texto).unwrap_or("");
            let _ = tipo;
            camadas.push(descomprime(dados).map_err(|e| format!("camada {d}: {e}"))?);
        }
        Ok((cfg, camadas))
    } else if let Some(m) = arquivos.get("manifest.json") {
        let m = le_json(m, "manifest.json")?;
        let primeiro = m.lista().first().ok_or("manifest.json vazio")?;
        let pega = |c: &str| -> Result<Vec<u8>, String> {
            let n = normaliza(c)?.ok_or("caminho vazio em manifest.json")?;
            arquivos
                .get(&n[1..])
                .cloned()
                .ok_or_else(|| format!("falta {c} na imagem"))
        };
        let cfg = pega(
            primeiro
                .get("Config")
                .and_then(J::texto)
                .ok_or("manifest.json sem Config")?,
        )?;
        let mut camadas = Vec::new();
        for l in primeiro.get("Layers").map(J::lista).unwrap_or_default() {
            let c = l.texto().ok_or("Layers invalido")?;
            let dados = pega(c)?;
            camadas.push(descomprime(&dados).map_err(|e| format!("camada {c}: {e}"))?);
        }
        Ok((cfg, camadas))
    } else {
        Err(
            "nao e uma imagem OCI nem do docker save (falta index.json ou manifest.json)"
                .to_string(),
        )
    }
}

/// Lê uma imagem: OCI (`index.json`) ou do `docker save` (`manifest.json`).
pub fn le(caminho: &Path) -> Result<Imagem, String> {
    let bytes = fs::read(caminho).map_err(|e| format!("{}: {e}", caminho.display()))?;
    le_bytes(&bytes)
}

/// A imagem a partir dos bytes do arquivo.
pub fn le_bytes(bytes: &[u8]) -> Result<Imagem, String> {
    let itens = tar::le(bytes).map_err(|e| format!("nao e uma imagem ({e})"))?;
    let mut arquivos = BTreeMap::new();
    for i in itens {
        if i.tipo == tar::ARQUIVO
            && let Some(c) = normaliza(&i.caminho)?
        {
            arquivos.insert(c[1..].to_string(), i.dados);
        }
    }
    let (config_dados, camadas) = partes(&arquivos)?;
    let config = config_de(&le_json(&config_dados, "configuracao")?);
    let mut mapa = BTreeMap::new();
    for c in &camadas {
        let itens = tar::le(c).map_err(|e| format!("camada: {e}"))?;
        aplica_camada(&itens, &mut mapa)?;
    }
    Ok(Imagem {
        config,
        entradas: mapa.into_values().collect(),
    })
}

/// Junta o que a imagem diz com o que o Compose pede (o Compose vence, como no Docker). Trocar
/// o `entrypoint` descarta o `Cmd` da imagem.
pub fn efetivo(config: &Config, compose: Option<&Manifesto>) -> Manifesto {
    let mut m = Manifesto {
        entrypoint: config.entrypoint.clone(),
        cmd: config.cmd.clone(),
        env: config.env.clone(),
        workdir: config.workdir.clone(),
        user: config.user.clone(),
        saude: config.saude.clone(),
        ..Manifesto::default()
    };
    if let Some(c) = compose {
        if !c.entrypoint.is_empty() {
            m.entrypoint = c.entrypoint.clone();
            m.cmd = Vec::new();
        }
        if !c.cmd.is_empty() {
            m.cmd = c.cmd.clone();
        }
        for (k, v) in &c.env {
            m.env.retain(|(x, _)| x != k);
            m.env.push((k.clone(), v.clone()));
        }
        if !c.workdir.is_empty() {
            m.workdir = c.workdir.clone();
        }
        if !c.user.is_empty() {
            m.user = c.user.clone();
        }
        m.volumes = c.volumes.clone();
        m.tmpfs = c.tmpfs.clone();
        m.memoria = c.memoria;
        m.processos = c.processos;
        m.avisos = c.avisos.clone();
        m.portas = c.portas.clone();
        m.rede = c.rede;
        m.reinicio = c.reinicio;
        if c.saude_off {
            m.saude = None;
        } else if c.saude.is_some() {
            m.saude.clone_from(&c.saude);
        }
    }
    if m.workdir.is_empty() {
        m.workdir = "/".to_string();
    }
    m
}

/// O que a linha de comando de `run` pediu, já com o texto do Compose lido do disco.
#[derive(Debug, Clone, PartialEq)]
pub struct Entrada {
    /// Caminho da imagem dado na linha de comando, se houve.
    pub imagem: Option<String>,
    /// Texto do Compose e a pasta dele (a base dos caminhos relativos).
    pub compose: Option<(String, PathBuf)>,
    pub resto: Vec<String>,
}

impl Entrada {
    /// Interpreta `run <imagem> [-f compose] [args...]` / `run -f compose [args...]`.
    pub fn analisa(a: &[String]) -> Result<Entrada, String> {
        let mut resto = a;
        let mut imagem = None;
        if let Some(p) = resto.first().filter(|p| p.as_str() != "-f") {
            imagem = Some(p.clone());
            resto = &resto[1..];
        }
        let mut compose = None;
        if resto.first().is_some_and(|p| p == "-f") {
            let c = resto.get(1).ok_or("-f precisa do caminho do compose")?;
            let texto = fs::read_to_string(c).map_err(|e| format!("{c}: {e}"))?;
            let dir = Path::new(c)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            compose = Some((texto, dir));
            resto = &resto[2..];
        }
        Ok(Entrada {
            imagem,
            compose,
            resto: resto.to_vec(),
        })
    }

    /// O Compose interpretado, com os caminhos do host relativos à pasta dele já resolvidos.
    pub fn compose(&self) -> Result<Option<Manifesto>, String> {
        let Some((texto, dir)) = &self.compose else {
            return Ok(None);
        };
        let mut m = crate::compose::parse(texto)?;
        for v in &mut m.volumes {
            v.host = dir.join(&v.host).to_string_lossy().into_owned();
            if let crate::compose::Cache::Bytes { path: Some(p), .. } = &mut v.cache {
                *p = dir.join(&*p).to_string_lossy().into_owned();
            }
        }
        Ok(Some(m))
    }

    /// Arquivo da imagem: o da linha de comando ou o `image:` do Compose.
    pub fn caminho_imagem(&self, compose: Option<&Manifesto>) -> Result<PathBuf, String> {
        // Arquivo existente vale como está; senão o nome é procurado na loja (`load`, `pull`, `build -t`).
        let resolve = |nome: &str, base: Option<&Path>| {
            let direto = base.map_or_else(|| PathBuf::from(nome), |d| d.join(nome));
            if direto.is_file() {
                return direto;
            }
            crate::loja::acha_imagem(nome).unwrap_or(direto)
        };
        if let Some(i) = &self.imagem {
            return Ok(resolve(i, None));
        }
        match (compose, &self.compose) {
            (Some(m), Some((_, dir))) if !m.imagem.is_empty() => Ok(resolve(&m.imagem, Some(dir))),
            (Some(_), _) => Err("o compose nao tem image: e nenhuma imagem foi dada".to_string()),
            _ => Err(
                "uso: loader run <imagem> [-f compose.yml] [args...] | run -f compose.yml [args...]"
                    .to_string(),
            ),
        }
    }

    /// Para o filho do AppContainer, que recebe isto por memória e não lê o disco.
    pub fn para_json(&self) -> String {
        let (texto, dir) = match &self.compose {
            Some((t, d)) => (Some(t.as_str()), Some(d.to_string_lossy().into_owned())),
            None => (None, None),
        };
        serde_json::json!({
            "imagem": self.imagem,
            "compose": texto,
            "dir": dir,
            "resto": self.resto,
        })
        .to_string()
    }

    pub fn de_json(s: &str) -> Result<Entrada, String> {
        let v: serde_json::Value = serde_json::from_str(s).map_err(|e| e.to_string())?;
        let texto = |k: &str| v[k].as_str().map(str::to_string);
        Ok(Entrada {
            imagem: texto("imagem"),
            compose: texto("compose").map(|t| (t, PathBuf::from(texto("dir").unwrap_or_default()))),
            resto: v["resto"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

/// A imagem e o manifesto efetivo. `bytes` é a imagem já em memória (o filho do AppContainer
/// a recebe do pai); sem ele o arquivo é lido do disco.
pub fn prepara_de(
    e: &Entrada,
    bytes: Option<&[u8]>,
) -> Result<(Imagem, Manifesto, Vec<String>), String> {
    let compose = e.compose()?;
    let img = match bytes {
        Some(b) => le_bytes(b)?,
        None => le(&e.caminho_imagem(compose.as_ref())?)?,
    };
    let m = efetivo(&img.config, compose.as_ref());
    if m.entrypoint.is_empty() && m.cmd.is_empty() && e.resto.is_empty() {
        return Err(
            "a imagem nao define Entrypoint nem Cmd: passe o programa nos argumentos".to_string(),
        );
    }
    Ok((img, m, e.resto.clone()))
}

impl Imagem {
    /// Monta a camada na tabela de arquivos em RAM, depois os volumes e os `tmpfs`.
    pub fn monta(&self, m: &Manifesto) -> Result<(), String> {
        let volumes = m
            .volumes
            .iter()
            .map(|v: &VolumeDecl| {
                let host =
                    std::path::absolute(&v.host).map_err(|e| format!("volume {}: {e}", v.guest))?;
                let cache = match &v.cache {
                    crate::compose::Cache::Direct => None,
                    crate::compose::Cache::Bytes { bytes, ram, path } => {
                        let cfg = crate::files::cache::Config {
                            bytes: *bytes,
                            ram: *ram,
                            caminho: path.as_ref().map(std::path::PathBuf::from),
                        };
                        Some(
                            crate::files::cache::Cache::novo(&host, &cfg, true)
                                .map_err(|e| format!("volume {}: {e}", v.guest))?,
                        )
                    }
                };
                Ok(Volume {
                    guest: v.guest.clone(),
                    host,
                    somente_leitura: v.somente_leitura,
                    cache,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut feitos: BTreeSet<String> = BTreeSet::new();
        for e in &self.entradas {
            // Pais que a camada não declarou (um tar pode listar só os arquivos).
            let mut acc = String::new();
            let comps: Vec<&str> = e.caminho.split('/').filter(|p| !p.is_empty()).collect();
            for p in &comps[..comps.len().saturating_sub(1)] {
                acc.push('/');
                acc.push_str(p);
                if feitos.insert(acc.clone()) {
                    files::semeia(&acc, S_IFDIR | 0o755, 0, 0, &[], None)?;
                }
            }
            match e.mode & S_IFMT {
                S_IFDIR => {
                    // Um pai implícito criado antes é substituído pelo declarado, com o modo certo.
                    feitos.insert(e.caminho.clone());
                    files::semeia(&e.caminho, e.mode, e.uid, e.gid, &[], None)?;
                }
                S_IFLNK => {
                    let alvo = String::from_utf8_lossy(&e.dados);
                    files::semeia(&e.caminho, e.mode, e.uid, e.gid, &[], Some(&alvo))?;
                }
                _ => files::semeia(&e.caminho, e.mode, e.uid, e.gid, &e.dados, None)?,
            }
        }
        for t in &m.tmpfs {
            files::semeia(t, S_IFDIR | 0o1777, 0, 0, &[], None)?;
        }
        files::monta_volumes(volumes)
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    fn f(caminho: &str, tipo: u8, dados: &[u8], alvo: &str) -> Item {
        Item {
            caminho: caminho.into(),
            tipo,
            mode: 0o644,
            dados: dados.to_vec(),
            alvo: alvo.into(),
            ..Item::default()
        }
    }

    fn nomes(m: &BTreeMap<String, No>) -> Vec<&str> {
        m.keys().map(String::as_str).collect()
    }

    #[test]
    fn camadas_com_remocao_e_pasta_opaca() {
        let mut m = BTreeMap::new();
        aplica_camada(
            &[
                f("etc/", tar::DIR, b"", ""),
                f("etc/a", tar::ARQUIVO, b"1", ""),
                f("etc/b", tar::ARQUIVO, b"2", ""),
                f("usr/lib/x", tar::ARQUIVO, b"x", ""),
                f("usr/lib/y", tar::ARQUIVO, b"y", ""),
                f("var/log/z", tar::ARQUIVO, b"z", ""),
                f("bin/sh", tar::LINK, b"", "busybox"),
            ],
            &mut m,
        )
        .unwrap();
        // O link nasce com o alvo como dados; o hardlink copia o conteúdo do alvo.
        m.insert(
            "/bin/busybox".into(),
            No {
                caminho: "/bin/busybox".into(),
                mode: S_IFREG | 0o755,
                uid: 0,
                gid: 0,
                dados: b"bb".to_vec(),
            },
        );
        aplica_camada(
            &[
                f("etc/.wh.a", tar::ARQUIVO, b"", ""),
                f("etc/b", tar::ARQUIVO, b"novo", ""),
                f("usr/lib/.wh..wh..opq", tar::ARQUIVO, b"", ""),
                f("usr/lib/w", tar::ARQUIVO, b"w", ""),
                f("var/.wh.log", tar::ARQUIVO, b"", ""),
                f("bin/bb2", tar::HARDLINK, b"", "bin/busybox"),
                f("./", tar::DIR, b"", ""),
            ],
            &mut m,
        )
        .unwrap();
        assert_eq!(
            nomes(&m),
            [
                "/bin/bb2",
                "/bin/busybox",
                "/bin/sh",
                "/etc",
                "/etc/b",
                "/usr/lib/w"
            ]
        );
        assert_eq!(m["/etc/b"].dados, b"novo");
        assert_eq!(m["/bin/bb2"].dados, b"bb");
        assert_eq!(m["/bin/sh"].mode & S_IFMT, S_IFLNK);
        // Sair da raiz ou hardlink sem alvo é erro.
        assert!(aplica_camada(&[f("../fora", tar::ARQUIVO, b"", "")], &mut m).is_err());
        assert!(aplica_camada(&[f("l", tar::HARDLINK, b"", "nao/existe")], &mut m).is_err());
    }

    #[test]
    fn camada_gzip_e_lida() {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(b"conteudo de uma camada").unwrap();
        let gz = e.finish().unwrap();
        assert_eq!(descomprime(&gz).unwrap(), b"conteudo de uma camada");
        assert_eq!(descomprime(b"puro").unwrap(), b"puro");
    }

    #[test]
    fn efetivo_junta_imagem_e_compose() {
        let img = Config {
            entrypoint: vec!["/bin/app".into()],
            cmd: vec!["padrao".into()],
            env: vec![("A".into(), "1".into()), ("B".into(), "2".into())],
            workdir: "/srv".into(),
            user: "nonroot".into(),
            saude: None,
        };
        let sem = efetivo(&img, None);
        assert_eq!(sem.argv(&[]), ["/bin/app", "padrao"]);
        assert_eq!(sem.workdir, "/srv");
        assert_eq!(sem.user, "nonroot");
        let c = crate::compose::parse(
            "services:\n  a:\n    entrypoint: /bin/outro\n    environment:\n      B: 3\n    user: root\n    mem_limit: 1g\n",
        )
        .unwrap();
        let m = efetivo(&img, Some(&c));
        // Trocar o entrypoint descarta o Cmd da imagem; o env do Compose vence por chave.
        assert_eq!(m.argv(&[]), ["/bin/outro"]);
        assert_eq!(m.env, [("A".into(), "1".into()), ("B".into(), "3".into())]);
        assert_eq!(m.workdir, "/srv");
        assert_eq!(m.memoria, Some(1 << 30));
        assert!(m.avisos.is_empty(), "{:?}", m.avisos);
    }
}
