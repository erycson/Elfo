//! Imagem OCI em arquivo único (degrau 7).
//!
//! `loader build <rootfs> <compose.yml> -o app.tar` empacota; `loader run app.tar [-f compose.yml]
//! [args]` run. O file é um contêiner from image OCI (um tar with `oci-layout`, `index.json`
//! e `blobs/sha256/*`) com uma só camada sem compressão, mais o `manifest.json` do `docker save`.
//! `run` também lê imagens do `docker save` e do layout OCI de várias camadas (inclusive as
//! distroless), com os marcadores de remoção (`.wh.*`). Camada comprimida (gzip) ainda não.
//!
//! A imagem leva só o que o programa é: o rootfs e `Entrypoint`, `Cmd`, `Env`, `WorkingDir`,
//! `User`. Volumes, limites e portas vêm do Compose que se passa a `run`, como no Docker. Ao
//! executar, o rootfs vira a camada do convidado, inteira na memória do loader: o que o convidado
//! escreve nela some na saída. Persistência só por volume (pasta do host).

use crate::compose::{Manifest, VolumeDecl};
use crate::files::{self, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Volume};
use crate::json::{self, J};
use crate::sha256;
use crate::tar::{self, Item};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const TYPE_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const TYPE_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const TYPE_LAYER: &str = "application/vnd.oci.image.layer.v1.tar";

/// O que a imagem diz sobre como executar o programa (a configuração OCI).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Config {
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    pub env: Vec<(String, String)>,
    pub workdir: String,
    pub user: String,
    pub health: Option<crate::health::Health>,
}

/// Uma entrada do rootfs, já resolvida (sem camadas).
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// Caminho absoluto no convidado (`/bin/app`).
    pub path: String,
    /// Modo com o tipo (`S_IFREG`, `S_IFDIR`, `S_IFLNK`).
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// Conteúdo do arquivo; para link, o alvo.
    pub data: Vec<u8>,
}

pub struct Image {
    pub config: Config,
    pub inputs: Vec<Node>,
}

/// Normaliza um caminho de tar para `/a/b`. `None` para a raiz; erro se sair dela (`..`).
fn normalize(c: &str) -> Result<Option<String>, String> {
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
fn walk(dir: &Path, guest: &str, out: &mut Vec<Node>) -> Result<(), String> {
    let mut names: Vec<(String, PathBuf)> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .map(|e| {
            e.map(|e| {
                (
                    files::name_in_guest(&e.file_name().to_string_lossy()),
                    e.path(),
                )
            })
            .map_err(|e| format!("{}: {e}", dir.display()))
        })
        .collect::<Result<_, _>>()?;
    names.sort();
    for (name, host) in names {
        let path = format!("{}/{name}", guest.trim_end_matches('/'));
        let (mode, target) =
            files::host_info(&host).map_err(|e| format!("{}: {e}", host.display()))?;
        match mode & S_IFMT {
            S_IFDIR => {
                out.push(Node {
                    path: path.clone(),
                    mode,
                    uid: 0,
                    gid: 0,
                    data: Vec::new(),
                });
                walk(&host, &path, out)?;
            }
            S_IFLNK => out.push(Node {
                path,
                mode,
                uid: 0,
                gid: 0,
                data: target.unwrap_or_default().into_bytes(),
            }),
            S_IFREG => {
                let data = fs::read(&host).map_err(|e| format!("{}: {e}", host.display()))?;
                out.push(Node {
                    path,
                    mode,
                    uid: 0,
                    gid: 0,
                    data,
                });
            }
            // Dispositivos, FIFOs e soquetes do disco não fazem parte de uma imagem.
            _ => {}
        }
    }
    Ok(())
}

fn digest(data: &[u8]) -> String {
    sha256::hex(data)
}

/// Empacota os nós numa camada tar (sem compressão).
pub fn layer_of(nodes: &[Node]) -> Vec<u8> {
    let mut layer = tar::Writer::default();
    for n in nodes {
        let (kind, name, target, data) = match n.mode & S_IFMT {
            S_IFDIR => (
                tar::DIR,
                format!("{}/", &n.path[1..]),
                String::new(),
                Vec::new(),
            ),
            S_IFLNK => (
                tar::LINK,
                n.path[1..].to_string(),
                String::from_utf8_lossy(&n.data).into_owned(),
                Vec::new(),
            ),
            _ => (
                tar::FILE,
                n.path[1..].to_string(),
                String::new(),
                n.data.clone(),
            ),
        };
        layer.write(&Item {
            path: name,
            kind,
            mode: n.mode & 0o7777,
            uid: n.uid,
            gid: n.gid,
            target,
            data,
        });
    }
    layer.close()
}

/// A imagem OCI (e do `docker save`) com uma só camada; `name` entra como `RepoTags`.
pub fn pack(layer: &[u8], cfg: &Config, name: Option<&str>) -> Vec<u8> {
    let layer_hex = digest(layer);

    let env: Vec<String> = cfg.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let config = format!(
        "{{\"architecture\":\"amd64\",\"os\":\"linux\",\"config\":{{\"Entrypoint\":{},\"Cmd\":{},\"Env\":{},\"WorkingDir\":{},\"User\":{}{}}},\"rootfs\":{{\"type\":\"layers\",\"diff_ids\":[\"sha256:{layer_hex}\"]}},\"history\":[{{\"created_by\":\"elfo build\"}}]}}",
        json::texts_list(&cfg.entrypoint),
        json::texts_list(&cfg.cmd),
        json::texts_list(&env),
        json::quotes(&cfg.workdir),
        json::quotes(&cfg.user),
        cfg.health.as_ref().map_or_else(String::new, |s| format!(
            ",\"Healthcheck\":{{\"Test\":{},\"Interval\":{},\"Timeout\":{},\"StartPeriod\":{},\"Retries\":{}}}",
            json::texts_list(&[vec!["CMD".to_string()], s.test.clone()].concat()),
            s.interval.as_nanos(),
            s.time.as_nanos(),
            s.start.as_nanos(),
            s.attempts
        )),
    );
    let config_hex = digest(config.as_bytes());
    let manifest = format!(
        "{{\"schemaVersion\":2,\"mediaType\":\"{TYPE_MANIFEST}\",\"config\":{{\"mediaType\":\"{TYPE_CONFIG}\",\"digest\":\"sha256:{config_hex}\",\"size\":{}}},\"layers\":[{{\"mediaType\":\"{TYPE_LAYER}\",\"digest\":\"sha256:{layer_hex}\",\"size\":{}}}]}}",
        config.len(),
        layer.len()
    );
    let manifest_hex = digest(manifest.as_bytes());
    let index = format!(
        "{{\"schemaVersion\":2,\"manifests\":[{{\"mediaType\":\"{TYPE_MANIFEST}\",\"digest\":\"sha256:{manifest_hex}\",\"size\":{}}}]}}",
        manifest.len()
    );
    // Formato do `docker save`: manifest.json aponta a configuração e as camadas.
    let tags = name.map_or_else(|| "null".to_string(), |n| format!("[{}]", json::quotes(n)));
    let docker = format!(
        "[{{\"Config\":\"blobs/sha256/{config_hex}\",\"RepoTags\":{tags},\"Layers\":[\"blobs/sha256/{layer_hex}\"]}}]"
    );

    let mut tarball = tar::Writer::default();
    let mut put = |name: String, data: &[u8]| {
        tarball.write(&Item {
            path: name,
            kind: tar::FILE,
            mode: 0o644,
            data: data.to_vec(),
            ..Item::default()
        });
    };
    put("oci-layout".into(), b"{\"imageLayoutVersion\":\"1.0.0\"}");
    put("index.json".into(), index.as_bytes());
    put("manifest.json".into(), docker.as_bytes());
    put(format!("blobs/sha256/{config_hex}"), config.as_bytes());
    put(format!("blobs/sha256/{manifest_hex}"), manifest.as_bytes());
    put(format!("blobs/sha256/{layer_hex}"), layer);
    tarball.close()
}

/// Empacota `rootfs` numa imagem OCI; `Entrypoint`, `Cmd`, `Env`, `WorkingDir` e `User` vêm do
/// serviço do Compose. Devolve quantas entradas a camada tem.
pub fn build(rootfs: &Path, compose: &str, output: &Path) -> Result<usize, String> {
    let m = crate::compose::parse(compose)?;
    if m.entrypoint.is_empty() && m.cmd.is_empty() {
        return Err("o Compose do build precisa de entrypoint ou command".to_string());
    }
    if !rootfs.is_dir() {
        return Err(format!("{} nao e uma pasta", rootfs.display()));
    }
    let mut nodes = Vec::new();
    walk(rootfs, "/", &mut nodes)?;

    let layer = layer_of(&nodes);
    let cfg = Config {
        entrypoint: m.entrypoint.clone(),
        cmd: m.cmd.clone(),
        env: m.env.clone(),
        workdir: m.workdir.clone(),
        user: m.user.clone(),
        health: if m.health_off { None } else { m.health.clone() },
    };
    let tarball = pack(&layer, &cfg, None);
    fs::write(output, &tarball).map_err(|e| format!("{}: {e}", output.display()))?;
    Ok(nodes.len())
}

/// Procura um blob pelo digest (`sha256:...`) e confere o conteúdo contra ele.
fn blob<'a>(files: &'a BTreeMap<String, Vec<u8>>, dig: &str) -> Result<&'a [u8], String> {
    let hex = dig
        .strip_prefix("sha256:")
        .ok_or_else(|| format!("digest nao suportado: {dig}"))?;
    let data = files
        .get(&format!("blobs/sha256/{hex}"))
        .ok_or_else(|| format!("falta o blob {dig}"))?;
    if digest(data) != hex {
        return Err(format!("o blob {dig} esta corrompido (digest nao confere)"));
    }
    Ok(data)
}

fn read_json(data: &[u8], o: &str) -> Result<J, String> {
    let t = std::str::from_utf8(data).map_err(|_| format!("{o}: nao e UTF-8"))?;
    json::parse(t).map_err(|e| format!("{o}: {e}"))
}

fn config_of(j: &J) -> Config {
    let c = j.get("config").or_else(|| j.get("Config"));
    let Some(c) = c else {
        return Config::default();
    };
    let env = c
        .texts("Env")
        .into_iter()
        .filter_map(|e| {
            e.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    Config {
        entrypoint: c.texts("Entrypoint"),
        cmd: c.texts("Cmd"),
        env,
        workdir: c
            .get("WorkingDir")
            .and_then(J::text)
            .unwrap_or("")
            .to_string(),
        user: c.get("User").and_then(J::text).unwrap_or("").to_string(),
        health: image_health(c),
    }
}

/// `Healthcheck` da configuração OCI (durações em nanossegundos; 0 vale o padrão do Docker).
fn image_health(c: &J) -> Option<crate::health::Health> {
    let h = c.get("Healthcheck")?;
    let test = crate::health::Health::test_of(&h.texts("Test")).ok()??;
    let mut s = crate::health::Health::new(test);
    let ns = |k: &str, default: std::time::Duration| {
        h.get(k)
            .and_then(J::number)
            .filter(|&n| n > 0.0)
            .map_or(default, |n| std::time::Duration::from_nanos(n as u64))
    };
    s.interval = ns("Interval", s.interval);
    s.time = ns("Timeout", s.time);
    s.start = h
        .get("StartPeriod")
        .and_then(J::number)
        .map_or(s.start, |n| std::time::Duration::from_nanos(n as u64));
    if let Some(n) = h.get("Retries").and_then(J::number).filter(|&n| n > 0.0) {
        s.attempts = n as u32;
    }
    Some(s)
}

/// Aplica uma camada sobre o que já existe: entradas novas substituem, `.wh.name` remove e
/// `.wh..wh..opq` esvazia a pasta (só o que veio de camadas anteriores).
pub fn apply_layer(items: &[Item], map: &mut BTreeMap<String, Node>) -> Result<(), String> {
    let remove_under = |map: &mut BTreeMap<String, Node>, c: &str| {
        let prefix = format!("{c}/");
        map.retain(|k, _| k != c && !k.starts_with(&prefix));
    };
    for i in items {
        let Some(path) = normalize(&i.path)? else {
            continue;
        };
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", &path));
        if name == ".wh..wh..opq" {
            let prefix = format!("{parent}/");
            map.retain(|k, _| !k.starts_with(&prefix));
            continue;
        }
        if let Some(target) = name.strip_prefix(".wh.") {
            remove_under(map, &format!("{parent}/{target}"));
            continue;
        }
        let perm = i.mode & 0o7777;
        let no = match i.kind {
            tar::DIR => Node {
                path: path.clone(),
                mode: S_IFDIR | perm,
                uid: i.uid,
                gid: i.gid,
                data: Vec::new(),
            },
            tar::LINK => Node {
                path: path.clone(),
                mode: S_IFLNK | 0o777,
                uid: i.uid,
                gid: i.gid,
                data: i.target.clone().into_bytes(),
            },
            tar::HARDLINK => {
                let origin = normalize(&i.target)?.and_then(|a| map.get(&a).cloned());
                let Some(o) = origin else {
                    return Err(format!("hardlink {path}: alvo {} nao existe", i.target));
                };
                Node {
                    path: path.clone(),
                    ..o
                }
            }
            tar::FILE => Node {
                path: path.clone(),
                mode: S_IFREG | perm,
                uid: i.uid,
                gid: i.gid,
                data: i.data.clone(),
            },
            // Dispositivos e FIFOs: não existem numa imagem sem privilégio.
            _ => continue,
        };
        // Um diretório que substitui outra coisa (ou o contrário) leva embora o que havia embaixo.
        if map.get(&path).is_some_and(|o| o.mode & S_IFMT != S_IFDIR) || no.mode & S_IFMT != S_IFDIR
        {
            remove_under(map, &path);
        }
        map.insert(path, no);
    }
    Ok(())
}

fn is_linux_amd64(m: &J) -> bool {
    m.get("platform").is_some_and(|p| {
        p.get("os").and_then(J::text) == Some("linux")
            && p.get("architecture").and_then(J::text) == Some("amd64")
    })
}

/// O digest do manifesto que serve a linux/amd64 num índice (ou o único, sem `platform`).
fn choose_manifest(index: &J) -> Result<String, String> {
    let ms = index.get("manifests").map(J::list).unwrap_or_default();
    ms.iter()
        .find(|m| is_linux_amd64(m))
        .or_else(|| ms.iter().find(|m| m.get("platform").is_none()))
        .and_then(|m| m.get("digest").and_then(J::text))
        .map(str::to_string)
        .ok_or_else(|| "nenhum manifesto linux/amd64 na imagem".to_string())
}

/// Configuração e camadas (cada uma sem compressão), de um tar OCI ou do `docker save`.
/// Camada em gzip ou zstd vira tar; tar puro passa como está (o formato vem dos primeiros bytes).
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut output = Vec::new();
    if data.starts_with(&[0x1f, 0x8b]) {
        flate2::read::MultiGzDecoder::new(data)
            .read_to_end(&mut output)
            .map_err(|e| format!("gzip: {e}"))?;
    } else if data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        ruzstd::decoding::StreamingDecoder::new(data)
            .map_err(|e| format!("zstd: {e}"))?
            .read_to_end(&mut output)
            .map_err(|e| format!("zstd: {e}"))?;
    } else {
        return Ok(data.to_vec());
    }
    Ok(output)
}

fn parts(files: &BTreeMap<String, Vec<u8>>) -> Result<(Vec<u8>, Vec<Vec<u8>>), String> {
    if let Some(idx) = files.get("index.json") {
        let mut dig = choose_manifest(&read_json(idx, "index.json")?)?;
        // Um índice pode apontar para outro (multi-arquitetura): desce até achar o manifesto.
        let m = loop {
            let j = read_json(blob(files, &dig)?, "manifesto")?;
            if j.get("config").is_some() {
                break j;
            }
            dig = choose_manifest(&j)?;
        };
        let cfg = blob(
            files,
            m.get("config")
                .and_then(|c| c.get("digest"))
                .and_then(J::text)
                .ok_or("manifesto sem config")?,
        )?
        .to_vec();
        let mut layers = Vec::new();
        for l in m.get("layers").map(J::list).unwrap_or_default() {
            let d = l
                .get("digest")
                .and_then(J::text)
                .ok_or("camada sem digest")?;
            let data = blob(files, d)?;
            let kind = l.get("mediaType").and_then(J::text).unwrap_or("");
            let _ = kind;
            layers.push(decompress(data).map_err(|e| format!("camada {d}: {e}"))?);
        }
        Ok((cfg, layers))
    } else if let Some(m) = files.get("manifest.json") {
        let m = read_json(m, "manifest.json")?;
        let first = m.list().first().ok_or("manifest.json vazio")?;
        let get = |c: &str| -> Result<Vec<u8>, String> {
            let n = normalize(c)?.ok_or("caminho vazio em manifest.json")?;
            files
                .get(&n[1..])
                .cloned()
                .ok_or_else(|| format!("falta {c} na imagem"))
        };
        let cfg = get(first
            .get("Config")
            .and_then(J::text)
            .ok_or("manifest.json sem Config")?)?;
        let mut layers = Vec::new();
        for l in first.get("Layers").map(J::list).unwrap_or_default() {
            let c = l.text().ok_or("Layers invalido")?;
            let data = get(c)?;
            layers.push(decompress(&data).map_err(|e| format!("camada {c}: {e}"))?);
        }
        Ok((cfg, layers))
    } else {
        Err(
            "nao e uma imagem OCI nem do docker save (falta index.json ou manifest.json)"
                .to_string(),
        )
    }
}

/// Lê uma imagem: OCI (`index.json`) ou do `docker save` (`manifest.json`).
pub fn read(path: &Path) -> Result<Image, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    read_bytes(&bytes)
}

/// A imagem a partir dos bytes do arquivo.
pub fn read_bytes(bytes: &[u8]) -> Result<Image, String> {
    let items = tar::read(bytes).map_err(|e| format!("nao e uma imagem ({e})"))?;
    let mut files = BTreeMap::new();
    for i in items {
        if i.kind == tar::FILE
            && let Some(c) = normalize(&i.path)?
        {
            files.insert(c[1..].to_string(), i.data);
        }
    }
    let (config_data, layers) = parts(&files)?;
    let config = config_of(&read_json(&config_data, "configuracao")?);
    let mut map = BTreeMap::new();
    for c in &layers {
        let items = tar::read(c).map_err(|e| format!("camada: {e}"))?;
        apply_layer(&items, &mut map)?;
    }
    Ok(Image {
        config,
        inputs: map.into_values().collect(),
    })
}

/// Junta o que a imagem diz com o que o Compose pede (o Compose vence, como no Docker). Trocar
/// o `entrypoint` descarta o `Cmd` da imagem.
pub fn effective(config: &Config, compose: Option<&Manifest>) -> Manifest {
    let mut m = Manifest {
        entrypoint: config.entrypoint.clone(),
        cmd: config.cmd.clone(),
        env: config.env.clone(),
        workdir: config.workdir.clone(),
        user: config.user.clone(),
        health: config.health.clone(),
        ..Manifest::default()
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
        m.memory = c.memory;
        m.processes = c.processes;
        m.warnings = c.warnings.clone();
        m.ports = c.ports.clone();
        m.network = c.network;
        m.restart = c.restart;
        if c.health_off {
            m.health = None;
        } else if c.health.is_some() {
            m.health.clone_from(&c.health);
        }
    }
    if m.workdir.is_empty() {
        m.workdir = "/".to_string();
    }
    m
}

/// O que a linha de comando de `run` pediu, já com o texto do Compose lido do disco.
#[derive(Debug, Clone, PartialEq)]
pub struct Input {
    /// Caminho da imagem dado na linha de comando, se houve.
    pub image: Option<String>,
    /// Texto do Compose e a pasta dele (a base dos caminhos relativos).
    pub compose: Option<(String, PathBuf)>,
    pub rest: Vec<String>,
}

impl Input {
    /// Interpreta `run <image> [-f compose] [args...]` / `run -f compose [args...]`.
    pub fn parse(a: &[String]) -> Result<Input, String> {
        let mut rest = a;
        let mut image = None;
        if let Some(p) = rest.first().filter(|p| p.as_str() != "-f") {
            image = Some(p.clone());
            rest = &rest[1..];
        }
        let mut compose = None;
        if rest.first().is_some_and(|p| p == "-f") {
            let c = rest.get(1).ok_or("-f precisa do caminho do compose")?;
            let text = fs::read_to_string(c).map_err(|e| format!("{c}: {e}"))?;
            let dir = Path::new(c)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            compose = Some((text, dir));
            rest = &rest[2..];
        }
        Ok(Input {
            image,
            compose,
            rest: rest.to_vec(),
        })
    }

    /// O Compose interpretado, com os caminhos do host relativos à pasta dele já resolvidos.
    pub fn compose(&self) -> Result<Option<Manifest>, String> {
        let Some((text, dir)) = &self.compose else {
            return Ok(None);
        };
        let mut m = crate::compose::parse(text)?;
        for v in &mut m.volumes {
            v.host = dir.join(&v.host).to_string_lossy().into_owned();
            if let crate::compose::Cache::Bytes { path: Some(p), .. } = &mut v.cache {
                *p = dir.join(&*p).to_string_lossy().into_owned();
            }
        }
        Ok(Some(m))
    }

    /// Arquivo da imagem: o da linha de comando ou o `image:` do Compose.
    pub fn path_image(&self, compose: Option<&Manifest>) -> Result<PathBuf, String> {
        // Arquivo existente vale como está; senão o nome é procurado na loja (`load`, `pull`, `build -t`).
        let resolve = |name: &str, base: Option<&Path>| {
            let direct = base.map_or_else(|| PathBuf::from(name), |d| d.join(name));
            if direct.is_file() {
                return direct;
            }
            crate::store::find_image(name).unwrap_or(direct)
        };
        if let Some(i) = &self.image {
            return Ok(resolve(i, None));
        }
        match (compose, &self.compose) {
            (Some(m), Some((_, dir))) if !m.image.is_empty() => Ok(resolve(&m.image, Some(dir))),
            (Some(_), _) => Err("o compose nao tem image: e nenhuma imagem foi dada".to_string()),
            _ => Err(
                "uso: loader run <imagem> [-f compose.yml] [args...] | run -f compose.yml [args...]"
                    .to_string(),
            ),
        }
    }

    /// Para o filho do AppContainer, que recebe isto por memória e não lê o disco.
    pub fn para_json(&self) -> String {
        let (text, dir) = match &self.compose {
            Some((t, d)) => (Some(t.as_str()), Some(d.to_string_lossy().into_owned())),
            None => (None, None),
        };
        serde_json::json!({
            "imagem": self.image,
            "compose": text,
            "dir": dir,
            "resto": self.rest,
        })
        .to_string()
    }

    pub fn from_json(s: &str) -> Result<Input, String> {
        let v: serde_json::Value = serde_json::from_str(s).map_err(|e| e.to_string())?;
        let text = |k: &str| v[k].as_str().map(str::to_string);
        Ok(Input {
            image: text("imagem"),
            compose: text("compose").map(|t| (t, PathBuf::from(text("dir").unwrap_or_default()))),
            rest: v["resto"]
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
pub fn prepare_of(
    e: &Input,
    bytes: Option<&[u8]>,
) -> Result<(Image, Manifest, Vec<String>), String> {
    let compose = e.compose()?;
    let img = match bytes {
        Some(b) => read_bytes(b)?,
        None => read(&e.path_image(compose.as_ref())?)?,
    };
    let m = effective(&img.config, compose.as_ref());
    if m.entrypoint.is_empty() && m.cmd.is_empty() && e.rest.is_empty() {
        return Err(
            "a imagem nao define Entrypoint nem Cmd: passe o programa nos argumentos".to_string(),
        );
    }
    Ok((img, m, e.rest.clone()))
}

impl Image {
    /// Monta a camada na tabela de arquivos em RAM, depois os volumes e os `tmpfs`.
    pub fn mount(&self, m: &Manifest) -> Result<(), String> {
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
                            path: path.as_ref().map(std::path::PathBuf::from),
                        };
                        Some(
                            crate::files::cache::Cache::new(&host, &cfg, true)
                                .map_err(|e| format!("volume {}: {e}", v.guest))?,
                        )
                    }
                };
                Ok(Volume {
                    guest: v.guest.clone(),
                    host,
                    only_read: v.only_read,
                    cache,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut done: BTreeSet<String> = BTreeSet::new();
        for e in &self.inputs {
            // Pais que a camada não declarou (um tar pode listar só os arquivos).
            let mut acc = String::new();
            let comps: Vec<&str> = e.path.split('/').filter(|p| !p.is_empty()).collect();
            for p in &comps[..comps.len().saturating_sub(1)] {
                acc.push('/');
                acc.push_str(p);
                if done.insert(acc.clone()) {
                    files::seed(&acc, S_IFDIR | 0o755, 0, 0, &[], None)?;
                }
            }
            match e.mode & S_IFMT {
                S_IFDIR => {
                    // Um pai implícito criado antes é substituído pelo declarado, com o modo certo.
                    done.insert(e.path.clone());
                    files::seed(&e.path, e.mode, e.uid, e.gid, &[], None)?;
                }
                S_IFLNK => {
                    let target = String::from_utf8_lossy(&e.data);
                    files::seed(&e.path, e.mode, e.uid, e.gid, &[], Some(&target))?;
                }
                _ => files::seed(&e.path, e.mode, e.uid, e.gid, &e.data, None)?,
            }
        }
        for t in &m.tmpfs {
            files::seed(t, S_IFDIR | 0o1777, 0, 0, &[], None)?;
        }
        files::mount_volumes(volumes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, kind: u8, data: &[u8], target: &str) -> Item {
        Item {
            path: path.into(),
            kind,
            mode: 0o644,
            data: data.to_vec(),
            target: target.into(),
            ..Item::default()
        }
    }

    fn names(m: &BTreeMap<String, Node>) -> Vec<&str> {
        m.keys().map(String::as_str).collect()
    }

    #[test]
    fn layers_with_removal_and_opaque_dir() {
        let mut m = BTreeMap::new();
        apply_layer(
            &[
                f("etc/", tar::DIR, b"", ""),
                f("etc/a", tar::FILE, b"1", ""),
                f("etc/b", tar::FILE, b"2", ""),
                f("usr/lib/x", tar::FILE, b"x", ""),
                f("usr/lib/y", tar::FILE, b"y", ""),
                f("var/log/z", tar::FILE, b"z", ""),
                f("bin/sh", tar::LINK, b"", "busybox"),
            ],
            &mut m,
        )
        .unwrap();
        // O link nasce com o alvo como dados; o hardlink copia o conteúdo do alvo.
        m.insert(
            "/bin/busybox".into(),
            Node {
                path: "/bin/busybox".into(),
                mode: S_IFREG | 0o755,
                uid: 0,
                gid: 0,
                data: b"bb".to_vec(),
            },
        );
        apply_layer(
            &[
                f("etc/.wh.a", tar::FILE, b"", ""),
                f("etc/b", tar::FILE, b"novo", ""),
                f("usr/lib/.wh..wh..opq", tar::FILE, b"", ""),
                f("usr/lib/w", tar::FILE, b"w", ""),
                f("var/.wh.log", tar::FILE, b"", ""),
                f("bin/bb2", tar::HARDLINK, b"", "bin/busybox"),
                f("./", tar::DIR, b"", ""),
            ],
            &mut m,
        )
        .unwrap();
        assert_eq!(
            names(&m),
            [
                "/bin/bb2",
                "/bin/busybox",
                "/bin/sh",
                "/etc",
                "/etc/b",
                "/usr/lib/w"
            ]
        );
        assert_eq!(m["/etc/b"].data, b"novo");
        assert_eq!(m["/bin/bb2"].data, b"bb");
        assert_eq!(m["/bin/sh"].mode & S_IFMT, S_IFLNK);
        // Sair da raiz ou hardlink sem alvo é erro.
        assert!(apply_layer(&[f("../fora", tar::FILE, b"", "")], &mut m).is_err());
        assert!(apply_layer(&[f("l", tar::HARDLINK, b"", "nao/existe")], &mut m).is_err());
    }

    #[test]
    fn gzip_layer_is_read() {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(b"conteudo de uma camada").unwrap();
        let gz = e.finish().unwrap();
        assert_eq!(decompress(&gz).unwrap(), b"conteudo de uma camada");
        assert_eq!(decompress(b"puro").unwrap(), b"puro");
    }

    #[test]
    fn effective_merges_image_and_compose() {
        let img = Config {
            entrypoint: vec!["/bin/app".into()],
            cmd: vec!["padrao".into()],
            env: vec![("A".into(), "1".into()), ("B".into(), "2".into())],
            workdir: "/srv".into(),
            user: "nonroot".into(),
            health: None,
        };
        let without = effective(&img, None);
        assert_eq!(without.argv(&[]), ["/bin/app", "padrao"]);
        assert_eq!(without.workdir, "/srv");
        assert_eq!(without.user, "nonroot");
        let c = crate::compose::parse(
            "services:\n  a:\n    entrypoint: /bin/outro\n    environment:\n      B: 3\n    user: root\n    mem_limit: 1g\n",
        )
        .unwrap();
        let m = effective(&img, Some(&c));
        // Trocar o entrypoint descarta o Cmd da imagem; o env do Compose vence por chave.
        assert_eq!(m.argv(&[]), ["/bin/outro"]);
        assert_eq!(m.env, [("A".into(), "1".into()), ("B".into(), "3".into())]);
        assert_eq!(m.workdir, "/srv");
        assert_eq!(m.memory, Some(1 << 30));
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    }
}
