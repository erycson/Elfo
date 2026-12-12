//! Arquivo do Docker Compose: um serviço vira o manifesto de execução.
//!
//! Chaves e formatos são os do Compose, em inglês. Chave que o Elfo ainda não trata é recusada
//! com erro, nunca ignorada em silêncio. O que não existe no Compose (marcado "extensão Elfo"):
//! `cache` no volume.

use crate::yaml::{self, Value};

/// Como o volume grava no host.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Cache {
    /// Grava no destino na hora.
    #[default]
    Direct,
    /// Write-back com esse limite de dados pendentes (extensão Elfo).
    Bytes {
        bytes: u64,
        ram: bool,
        path: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct VolumeDecl {
    pub guest: String,
    pub host: String,
    pub only_read: bool,
    pub cache: Cache,
}

/// Parâmetros da execução de um serviço.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Manifest {
    /// `image` do Compose (arquivo da imagem, relativo à pasta do Compose), vazio se não definido.
    pub image: String,
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    /// Vazio quando o Compose não define: vale o da imagem (ou `/`).
    pub workdir: String,
    /// `user` do Compose, vazio se não definido.
    pub user: String,
    pub env: Vec<(String, String)>,
    pub volumes: Vec<VolumeDecl>,
    /// Pastas só em memória (`tmpfs`).
    pub tmpfs: Vec<String>,
    /// Limite de memória comprometida por processo, em bytes.
    pub memory: Option<u64>,
    /// Máximo de processos simultâneos.
    pub processes: Option<u32>,
    /// Avisos para o usuário (o que foi pedido e o Elfo não aplica).
    pub warnings: Vec<String>,
    /// Portas publicadas: (porta do host, porta do convidado).
    pub ports: Vec<(u16, u16)>,
    pub network: Network,
    /// Nomes de `networks` do serviço (resolvidos em `network` por `parse`).
    pub networks: Vec<String>,
    /// `healthcheck` do serviço; vence o da imagem.
    pub health: Option<crate::health::Health>,
    /// `healthcheck: {disable: true}` ou `test: [NONE]`: o da imagem não vale.
    pub health_off: bool,
    pub restart: crate::health::Restart,
}

/// O que o contêiner enxerga da rede (AppContainer: capacidades de rede).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    /// Saída para a internet e para a rede local, e servidores; portas do convidado traduzidas.
    #[default]
    Bridge,
    /// `network_mode: none`: só o que é interno ao contêiner.
    None,
    /// Só redes `internal: true`: sem internet, só a rede privada.
    Internal,
    /// `network_mode: host`: as portas do convidado são as do host.
    Host,
}

impl Manifest {
    /// O que executar: `entrypoint` seguido dos argumentos dados, ou do `command` se não houver.
    pub fn argv(&self, extra: &[String]) -> Vec<String> {
        let mut v = self.entrypoint.clone();
        v.extend(if extra.is_empty() {
            self.cmd.clone()
        } else {
            extra.to_vec()
        });
        v
    }
}

/// Divide como o shell: espaços separam; aspas simples ou duplas agrupam. A barra invertida é
/// literal (caminhos do Windows).
fn words(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut has = false;
    let mut quotes: Option<char> = None;
    for c in s.chars() {
        match (quotes, c) {
            (Some(q), c) if c == q => quotes = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => {
                quotes = Some(c);
                has = true;
            }
            (None, c) if c.is_whitespace() => {
                if has {
                    out.push(std::mem::take(&mut current));
                    has = false;
                }
            }
            (None, c) => {
                current.push(c);
                has = true;
            }
        }
    }
    if quotes.is_some() {
        return Err("aspas sem fechar".to_string());
    }
    if has {
        out.push(current);
    }
    Ok(out)
}

/// Tamanho no formato do Compose: `b`, `k`/`kb`, `m`/`mb`, `g`/`gb` (sem sufixo, bytes).
pub fn size(s: &str) -> Result<u64, String> {
    let t = s.trim().to_ascii_lowercase();
    let end = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let mult = match &t[end..] {
        "" | "b" => 1u64,
        "k" | "kb" => 1 << 10,
        "m" | "mb" => 1 << 20,
        "g" | "gb" => 1 << 30,
        _ => return Err(format!("tamanho invalido: {s}")),
    };
    t[..end]
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("tamanho invalido: {s}"))
}

fn boolean(s: &str) -> Result<bool, String> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Ok(true),
        "false" | "no" | "off" => Ok(false),
        _ => Err(format!("esperava true ou false, veio {s}")),
    }
}

fn scalar<'a>(v: &'a Value, location: &str) -> Result<&'a str, String> {
    v.text()
        .ok_or_else(|| format!("{location}: esperava um valor simples"))
}

/// `command` e `entrypoint`: texto (dividido como o shell) ou lista.
fn command(v: &Value, location: &str) -> Result<Vec<String>, String> {
    match v {
        Value::Scalar(s) => words(s).map_err(|e| format!("{location}: {e}")),
        Value::List(l) => l
            .iter()
            .map(|x| scalar(x, location).map(str::to_string))
            .collect(),
        Value::Map(_) => Err(format!("{location}: esperava texto ou lista")),
    }
}

fn environment(v: &Value, env: &mut Vec<(String, String)>) -> Result<(), String> {
    let mut put = |k: &str, val: Option<String>| {
        // Sem valor, herda do ambiente do host (como o Compose); sem nada lá, não define.
        if let Some(val) = val.or_else(|| std::env::var(k).ok()) {
            env.retain(|(x, _)| x != k);
            env.push((k.to_string(), val));
        }
    };
    match v {
        Value::Map(m) => {
            for (k, val) in m {
                let t = scalar(val, &format!("environment.{k}"))?;
                put(k, (!t.is_empty()).then(|| t.to_string()));
            }
        }
        Value::List(l) => {
            for x in l {
                let t = scalar(x, "environment")?;
                match t.split_once('=') {
                    Some((k, val)) if !k.is_empty() => put(k, Some(val.to_string())),
                    None if !t.is_empty() => put(t, None),
                    _ => return Err(format!("environment: item invalido: {t}")),
                }
            }
        }
        Value::Scalar(_) => return Err("environment: esperava mapa ou lista".to_string()),
    }
    Ok(())
}

fn is_host_path(s: &str) -> bool {
    let b = s.as_bytes();
    s.starts_with(['/', '.', '~', '\\'])
        || s.contains(['/', '\\'])
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// Forma curta: `origin:destination[:mode]`; a origem pode ter letra de unidade (`D:\data`).
fn volume_short(s: &str) -> Result<VolumeDecl, String> {
    let mut parts: Vec<String> = Vec::new();
    for p in s.split(':') {
        let so_um = parts.len() == 1;
        match parts.last_mut() {
            // `D` seguido de `\data` ou `/data`: a letra de unidade volta para o caminho.
            Some(prev)
                if so_um
                    && prev.len() == 1
                    && prev.as_bytes()[0].is_ascii_alphabetic()
                    && p.starts_with(['\\', '/']) =>
            {
                prev.push(':');
                prev.push_str(p);
            }
            _ => parts.push(p.to_string()),
        }
    }
    let (origin, destination, mode) = match parts.as_slice() {
        [o, d] => (o, d, ""),
        [o, d, m] => (o, d, m.as_str()),
        _ => return Err(format!("volumes: formato invalido: {s}")),
    };
    // Sem barra nem unidade, a origem é o nome de um volume gerenciado pelo Elfo.
    let origin = if is_host_path(origin) {
        origin.clone()
    } else {
        crate::store::volume(origin)?.to_string_lossy().into_owned()
    };
    if !destination.starts_with('/') {
        return Err(format!("volumes: {s}: o destino precisa ser absoluto"));
    }
    let mut ro = false;
    for m in mode.split(',').filter(|m| !m.is_empty()) {
        match m {
            "ro" => ro = true,
            "rw" => ro = false,
            other => return Err(format!("volumes: {s}: modo nao suportado: {other}")),
        }
    }
    Ok(VolumeDecl {
        guest: destination.clone(),
        host: origin,
        only_read: ro,
        cache: Cache::Direct,
    })
}

/// `cache` do volume (extensão Elfo): `direct`, um tamanho, ou `{size, storage, path}`.
fn cache(v: &Value) -> Result<Cache, String> {
    match v {
        Value::Scalar(s) if s == "direct" => Ok(Cache::Direct),
        Value::Scalar(s) => Ok(Cache::Bytes {
            bytes: size(s).map_err(|e| format!("cache: {e}"))?,
            ram: false,
            path: None,
        }),
        Value::Map(m) => {
            let (mut bytes, mut ram, mut path) = (None, false, None);
            for (k, val) in m {
                let t = scalar(val, &format!("cache.{k}"))?;
                match k.as_str() {
                    "size" => bytes = Some(size(t).map_err(|e| format!("cache: {e}"))?),
                    "storage" => {
                        ram = match t {
                            "ram" => true,
                            "file" => false,
                            _ => return Err(format!("cache.storage: use file ou ram, veio {t}")),
                        }
                    }
                    "path" => path = Some(t.to_string()),
                    _ => return Err(format!("cache: chave desconhecida: {k}")),
                }
            }
            let bytes = bytes.ok_or("cache: falta size")?;
            Ok(Cache::Bytes { bytes, ram, path })
        }
        Value::List(_) => Err("cache: esperava texto ou mapa".to_string()),
    }
}

/// Forma longa de um volume.
fn volume_long(m: &[(String, Value)], m_out: &mut Manifest) -> Result<(), String> {
    let (mut kind, mut origin, mut destination, mut ro, mut c) =
        ("volume".to_string(), None, None, false, Cache::Direct);
    for (k, v) in m {
        match k.as_str() {
            "type" => kind = scalar(v, "volumes.type")?.to_string(),
            "source" => origin = Some(scalar(v, "volumes.source")?.to_string()),
            "target" => destination = Some(scalar(v, "volumes.target")?.to_string()),
            "read_only" => ro = boolean(scalar(v, "volumes.read_only")?)?,
            "cache" => c = cache(v)?,
            other => return Err(format!("volumes: chave nao suportada: {other}")),
        }
    }
    let destination = destination.ok_or("volumes: falta target")?;
    if !destination.starts_with('/') {
        return Err(format!(
            "volumes: target {destination}: precisa ser absoluto"
        ));
    }
    match kind.as_str() {
        "bind" => {
            let host = origin.ok_or("volumes: bind sem source")?;
            m_out.volumes.push(VolumeDecl {
                guest: destination,
                host,
                only_read: ro,
                cache: c,
            });
        }
        "tmpfs" => m_out.tmpfs.push(destination),
        "volume" => {
            let name = origin.ok_or("volumes: volume sem source")?;
            m_out.volumes.push(VolumeDecl {
                guest: destination,
                host: crate::store::volume(&name)?.to_string_lossy().into_owned(),
                only_read: ro,
                cache: c,
            });
        }
        other => return Err(format!("volumes: type nao suportado: {other}")),
    }
    Ok(())
}

/// `ports`: (host, convidado). Sem porta publicada o Docker escolhe uma ao acaso; aqui a porta
/// do convidado já vira uma porta livre do host (ver `ports.rs`), então nada a registrar.
fn port(v: &Value, output: &mut Vec<(u16, u16)>) -> Result<(), String> {
    let (published, target) = match v {
        Value::Scalar(s) => {
            let s = s.split('/').next().unwrap_or("");
            let p: Vec<&str> = s.split(':').collect();
            match p.as_slice() {
                [a] => (None, a.to_string()),
                [pub_, a] | [_, pub_, a] => (Some(pub_.to_string()), a.to_string()),
                _ => return Err(format!("ports: formato invalido: {s}")),
            }
        }
        Value::Map(m) => {
            let mut target = None;
            let mut published = None;
            for (k, val) in m {
                match k.as_str() {
                    "target" => target = Some(scalar(val, "ports.target")?.to_string()),
                    "published" => published = Some(scalar(val, "ports.published")?.to_string()),
                    "protocol" | "host_ip" | "mode" | "name" | "app_protocol" => {}
                    other => return Err(format!("ports: chave nao suportada: {other}")),
                }
            }
            (published, target.ok_or("ports: falta target")?)
        }
        Value::List(_) => return Err("ports: item invalido".to_string()),
    };
    let number = |t: &str| {
        t.parse::<u16>()
            .ok()
            .filter(|&n| n != 0)
            .ok_or_else(|| format!("ports: porta invalida ou intervalo nao suportado: {t}"))
    };
    let guest = number(&target)?;
    if let Some(p) = published.filter(|p| !p.is_empty()) {
        output.push((number(&p)?, guest));
    }
    Ok(())
}

/// `networks` do serviço: lista de nomes ou mapa nome -> opções.
fn networks_of(v: &Value) -> Result<Vec<String>, String> {
    match v {
        Value::List(l) => l
            .iter()
            .map(|x| scalar(x, "networks").map(str::to_string))
            .collect(),
        Value::Map(m) => Ok(m.iter().map(|(k, _)| k.clone()).collect()),
        Value::Scalar(_) => Err("networks: esperava lista ou mapa".to_string()),
    }
}

/// `healthcheck` do serviço.
fn health_of(v: &Value, r: &mut Manifest) -> Result<(), String> {
    use crate::health::{Health, duration};
    let m = v.map().ok_or("healthcheck: esperava um mapa")?;
    let mut s = Health::new(Vec::new());
    let mut test = None;
    for (k, val) in m {
        let t = |location: &str| scalar(val, location).map(str::to_string);
        match k.as_str() {
            "test" => {
                let list = match val {
                    Value::Scalar(t) => vec!["CMD-SHELL".to_string(), t.clone()],
                    Value::List(l) => l
                        .iter()
                        .map(|x| scalar(x, "healthcheck.test").map(str::to_string))
                        .collect::<Result<_, _>>()?,
                    Value::Map(_) => return Err("healthcheck.test invalido".to_string()),
                };
                test = Some(Health::test_of(&list)?);
            }
            "interval" => s.interval = duration(&t("healthcheck.interval")?)?,
            "timeout" => s.time = duration(&t("healthcheck.timeout")?)?,
            "start_period" => s.start = duration(&t("healthcheck.start_period")?)?,
            "start_interval" => {
                duration(&t("healthcheck.start_interval")?)?;
            }
            "retries" => {
                s.attempts = t("healthcheck.retries")?
                    .parse()
                    .map_err(|_| "healthcheck.retries invalido".to_string())?;
            }
            "disable" => r.health_off = t("healthcheck.disable")? == "true",
            other => return Err(format!("healthcheck: chave nao suportada: {other}")),
        }
    }
    match test {
        Some(None) => r.health_off = true,
        Some(Some(t)) if !r.health_off => {
            s.test = t;
            r.health = Some(s);
        }
        None if !r.health_off => return Err("healthcheck: falta test".to_string()),
        _ => {}
    }
    Ok(())
}

fn tmpfs_of(v: &Value, out: &mut Manifest) -> Result<(), String> {
    let items: Vec<&Value> = match v {
        Value::List(l) => l.iter().collect(),
        Value::Scalar(_) => vec![v],
        Value::Map(_) => return Err("tmpfs: esperava texto ou lista".to_string()),
    };
    for i in items {
        let t = scalar(i, "tmpfs")?;
        if t.contains(':') {
            return Err(format!("tmpfs {t}: opcoes ainda nao sao suportadas"));
        }
        if !t.starts_with('/') {
            return Err(format!("tmpfs {t}: precisa ser absoluto"));
        }
        out.tmpfs.push(t.to_string());
    }
    Ok(())
}

fn service(m: &[(String, Value)]) -> Result<Manifest, String> {
    let mut r = Manifest::default();
    for (k, v) in m {
        match k.as_str() {
            "image" => r.image = scalar(v, k)?.to_string(),
            "container_name" | "hostname" => {
                scalar(v, k)?;
            }
            "entrypoint" => r.entrypoint = command(v, k)?,
            "command" => r.cmd = command(v, k)?,
            "working_dir" => {
                let t = scalar(v, k)?;
                if !t.starts_with('/') {
                    return Err("working_dir: precisa ser absoluto".to_string());
                }
                r.workdir = t.to_string();
            }
            "environment" => environment(v, &mut r.env)?,
            "user" => {
                r.user = scalar(v, k)?.to_string();
            }
            "volumes" => {
                let items = v.list().ok_or("volumes: esperava uma lista")?;
                for i in items {
                    match i {
                        Value::Scalar(s) => {
                            let d = volume_short(s)?;
                            r.volumes.push(d);
                        }
                        Value::Map(mm) => volume_long(mm, &mut r)?,
                        Value::List(_) => return Err("volumes: item invalido".to_string()),
                    }
                }
            }
            "tmpfs" => tmpfs_of(v, &mut r)?,
            "mem_limit" => {
                r.memory = Some(size(scalar(v, k)?).map_err(|e| format!("mem_limit: {e}"))?)
            }
            "pids_limit" => {
                let t = scalar(v, k)?;
                r.processes = match t.parse::<i64>() {
                    Ok(-1) => None,
                    Ok(n) if n > 0 => {
                        Some(u32::try_from(n).map_err(|_| format!("pids_limit: {t}"))?)
                    }
                    _ => return Err(format!("pids_limit: numero invalido: {t}")),
                };
            }
            "ports" => {
                for p in v.list().ok_or("ports: esperava uma lista")? {
                    port(p, &mut r.ports)?;
                }
            }
            "networks" => r.networks = networks_of(v)?,
            "restart" => r.restart = crate::health::Restart::parse(scalar(v, k)?)?,
            "healthcheck" => health_of(v, &mut r)?,
            "network_mode" => {
                r.network = match scalar(v, k)? {
                    "none" => Network::None,
                    "bridge" | "default" => Network::Bridge,
                    "host" => Network::Host,
                    other => return Err(format!("network_mode: {other} nao suportado")),
                }
            }
            x if x.starts_with("x-") => {}
            other => return Err(format!("chave do servico ainda nao suportada: {other}")),
        }
    }
    Ok(r)
}

/// Lê um arquivo do Compose com um único serviço.
pub fn parse(text: &str) -> Result<Manifest, String> {
    let root = yaml::parse(text).map_err(|e| format!("compose: {e}"))?;
    let Some(top) = root.map() else {
        return Err("compose: esperava um mapa no topo".to_string());
    };
    let mut services = None;
    let mut internals: Vec<&str> = Vec::new();
    let mut known: Vec<&str> = Vec::new();
    for (k, v) in top {
        match k.as_str() {
            "services" => services = Some(v),
            "networks" => {
                for (name, o) in v.map().ok_or("networks: esperava um mapa")? {
                    known.push(name);
                    let internal = o.map().is_some_and(|m| {
                        m.iter().any(|(c, x)| {
                            c == "internal" && matches!(x, Value::Scalar(t) if t == "true")
                        })
                    });
                    if internal {
                        internals.push(name);
                    }
                }
            }
            "version" | "name" | "volumes" => {}
            x if x.starts_with("x-") => {}
            other => {
                return Err(format!(
                    "compose: chave do topo ainda nao suportada: {other}"
                ));
            }
        }
    }
    let services = services
        .and_then(Value::map)
        .ok_or("compose: falta a chave services")?;
    match services {
        [(name, v)] => {
            let m = v
                .map()
                .ok_or_else(|| format!("compose: servico {name}: esperava um mapa"))?;
            let mut r = service(m).map_err(|e| format!("compose: servico {name}: {e}"))?;
            if let Some(x) = r
                .networks
                .iter()
                .find(|x| *x != "default" && !known.contains(&x.as_str()))
            {
                return Err(format!(
                    "compose: servico {name}: a rede {x} nao foi declarada em networks"
                ));
            }
            // Com mais de uma rede basta uma externa para o contêiner chegar à internet.
            if r.network == Network::Bridge
                && !r.networks.is_empty()
                && r.networks.iter().all(|x| internals.contains(&x.as_str()))
            {
                r.network = Network::Internal;
            }
            Ok(r)
        }
        [] => Err("compose: nenhum servico".to_string()),
        _ => Err("compose: so um servico por vez e suportado".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_service() {
        let m = parse(
            "services:\n  app:\n    image: app:1\n    entrypoint: /bin/app --x\n    command: [a, \"b c\"]\n    \
             working_dir: /srv\n    user: nonroot\n    environment:\n      A: 1\n      B: dois=2\n    \
             volumes:\n      - \"C:\\\\meus dados:/dados:ro\"\n      - ./out:/out\n      - type: bind\n        \
             source: /h\n        target: /h2\n        read_only: true\n        cache: 256MB\n    \
             tmpfs:\n      - /tmp\n    mem_limit: 512m\n    pids_limit: 8\n    ports:\n      - \"8080:80\"\n      - \"90:90\"\n",
        )
        .unwrap();
        assert_eq!(m.entrypoint, ["/bin/app", "--x"]);
        assert_eq!(m.cmd, ["a", "b c"]);
        assert_eq!(m.workdir, "/srv");
        assert_eq!(
            m.env,
            [("A".into(), "1".into()), ("B".into(), "dois=2".into())]
        );
        assert_eq!(m.volumes[0].host, "C:\\meus dados");
        assert_eq!(m.volumes[0].guest, "/dados");
        assert!(m.volumes[0].only_read && !m.volumes[1].only_read);
        assert_eq!(m.volumes[1].host, "./out");
        assert!(m.volumes[2].only_read);
        assert_eq!(
            m.volumes[2].cache,
            Cache::Bytes {
                bytes: 256 << 20,
                ram: false,
                path: None
            }
        );
        assert_eq!(m.tmpfs, ["/tmp"]);
        assert_eq!(m.memory, Some(512 << 20));
        assert_eq!(m.processes, Some(8));
        assert_eq!((m.image.as_str(), m.user.as_str()), ("app:1", "nonroot"));
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
        assert_eq!(m.ports, [(8080, 80), (90, 90)]);
        assert_eq!(m.argv(&[]), ["/bin/app", "--x", "a", "b c"]);
        assert_eq!(m.argv(&["z".into()]), ["/bin/app", "--x", "z"]);
    }

    #[test]
    fn windows_drive_in_short_form() {
        let m = parse("services:\n  a:\n    command: x\n    volumes:\n      - D:\\dados:/d\n      - E:/x:/y:rw\n").unwrap();
        assert_eq!(m.volumes[0].host, "D:\\dados");
        assert_eq!(m.volumes[1].host, "E:/x");
    }

    #[test]
    fn cache_in_map_form() {
        let m = parse(
            "services:\n  a:\n    command: x\n    volumes:\n      - type: bind\n        source: /h\n        target: /d\n        \
             cache: {size: 1gb, storage: ram}\n",
        )
        .unwrap();
        assert_eq!(
            m.volumes[0].cache,
            Cache::Bytes {
                bytes: 1 << 30,
                ram: true,
                path: None
            }
        );
    }

    #[test]
    fn named_volume_becomes_store_dir() {
        let m = parse(
            "services:
  a:
    command: x
    volumes:
      - dados_elfo_teste:/d
      - type: volume
        source: outro_elfo_teste
        target: /o
volumes:
  dados_elfo_teste:
  outro_elfo_teste:
",
        )
        .unwrap();
        assert!(m.volumes[0].host.ends_with("dados_elfo_teste"));
        assert!(std::path::Path::new(&m.volumes[1].host).is_dir());
    }

    #[test]
    fn internal_networks_and_none_mode() {
        let t = |s: &str| parse(s).expect("parse").network;
        assert_eq!(t("services:\n  a:\n    command: x\n"), Network::Bridge);
        assert_eq!(
            t("services:\n  a:\n    command: x\n    network_mode: none\n"),
            Network::None
        );
        assert_eq!(
            t("services:\n  a:\n    command: x\n    network_mode: host\n"),
            Network::Host
        );
        let base = "networks:\n  fora: {}\n  dentro:\n    internal: true\nservices:\n  a:\n    command: x\n    networks:\n";
        assert_eq!(t(&format!("{base}      - dentro\n")), Network::Internal);
        assert_eq!(
            t(&format!("{base}      - dentro\n      - fora\n")),
            Network::Bridge
        );
    }

    #[test]
    fn compose_rejects_errors() {
        for bad in [
            "services:\n  a:\n    command: x\n    user: 1\n    who: 1\n",
            "services:\n  a:\n    command: x\n    volumes:\n      - /h:rel\n",
            "services:\n  a:\n    command: x\n    mem_limit: 0\n",
            "services:\n  a:\n    command: x\n    working_dir: rel\n",
            "services:\n  a:\n    command: x\n  b:\n    command: y\n",
            "services:\n  a:\n    command: \"aberta\n",
            "networks:\n  r: {}\nservices:\n  a:\n    command: x\n    networks: [outra]\n",
            "services:\n  a:\n    command: x\n    network_mode: \"service:b\"\n",
            "services:\n  a:\n    command: x\n    ports:\n      - \"8000-8010:80\"\n",
            "command: x\n",
            "services:\n  a:\n    command: x\n    tmpfs: /t:size=1m\n",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
