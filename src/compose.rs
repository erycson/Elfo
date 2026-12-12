//! Arquivo do Docker Compose: um serviço vira o manifesto de execução.
//!
//! Chaves e formatos são os do Compose, em inglês. Chave que o Elfo ainda não trata é recusada
//! com erro, nunca ignorada em silêncio. O que não existe no Compose (marcado "extensão Elfo"):
//! `cache` no volume.

use crate::yaml::{self, Valor};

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
    pub somente_leitura: bool,
    pub cache: Cache,
}

/// Parâmetros da execução de um serviço.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Manifesto {
    /// `image` do Compose (arquivo da imagem, relativo à pasta do Compose), vazio se não definido.
    pub imagem: String,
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
    pub memoria: Option<u64>,
    /// Máximo de processos simultâneos.
    pub processos: Option<u32>,
    /// Avisos para o usuário (o que foi pedido e o Elfo não aplica).
    pub avisos: Vec<String>,
    /// Portas publicadas: (porta do host, porta do convidado).
    pub portas: Vec<(u16, u16)>,
    pub rede: Rede,
    /// Nomes de `networks` do serviço (resolvidos em `rede` por `parse`).
    pub redes: Vec<String>,
    /// `healthcheck` do serviço; vence o da imagem.
    pub saude: Option<crate::saude::Saude>,
    /// `healthcheck: {disable: true}` ou `test: [NONE]`: o da imagem não vale.
    pub saude_off: bool,
    pub reinicio: crate::saude::Reinicio,
}

/// O que o contêiner enxerga da rede (AppContainer: capacidades de rede).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Rede {
    /// Saída para a internet e para a rede local, e servidores; portas do convidado traduzidas.
    #[default]
    Bridge,
    /// `network_mode: none`: só o que é interno ao contêiner.
    Nenhuma,
    /// Só redes `internal: true`: sem internet, só a rede privada.
    Interna,
    /// `network_mode: host`: as portas do convidado são as do host.
    Host,
}

impl Manifesto {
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
fn palavras(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut atual = String::new();
    let mut tem = false;
    let mut aspas: Option<char> = None;
    for c in s.chars() {
        match (aspas, c) {
            (Some(q), c) if c == q => aspas = None,
            (Some(_), c) => atual.push(c),
            (None, '"' | '\'') => {
                aspas = Some(c);
                tem = true;
            }
            (None, c) if c.is_whitespace() => {
                if tem {
                    out.push(std::mem::take(&mut atual));
                    tem = false;
                }
            }
            (None, c) => {
                atual.push(c);
                tem = true;
            }
        }
    }
    if aspas.is_some() {
        return Err("aspas sem fechar".to_string());
    }
    if tem {
        out.push(atual);
    }
    Ok(out)
}

/// Tamanho no formato do Compose: `b`, `k`/`kb`, `m`/`mb`, `g`/`gb` (sem sufixo, bytes).
pub fn tamanho(s: &str) -> Result<u64, String> {
    let t = s.trim().to_ascii_lowercase();
    let fim = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let mult = match &t[fim..] {
        "" | "b" => 1u64,
        "k" | "kb" => 1 << 10,
        "m" | "mb" => 1 << 20,
        "g" | "gb" => 1 << 30,
        _ => return Err(format!("tamanho invalido: {s}")),
    };
    t[..fim]
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("tamanho invalido: {s}"))
}

fn booleano(s: &str) -> Result<bool, String> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Ok(true),
        "false" | "no" | "off" => Ok(false),
        _ => Err(format!("esperava true ou false, veio {s}")),
    }
}

fn escalar<'a>(v: &'a Valor, onde: &str) -> Result<&'a str, String> {
    v.texto()
        .ok_or_else(|| format!("{onde}: esperava um valor simples"))
}

/// `command` e `entrypoint`: texto (dividido como o shell) ou lista.
fn comando(v: &Valor, onde: &str) -> Result<Vec<String>, String> {
    match v {
        Valor::Escalar(s) => palavras(s).map_err(|e| format!("{onde}: {e}")),
        Valor::Lista(l) => l
            .iter()
            .map(|x| escalar(x, onde).map(str::to_string))
            .collect(),
        Valor::Mapa(_) => Err(format!("{onde}: esperava texto ou lista")),
    }
}

fn ambiente(v: &Valor, env: &mut Vec<(String, String)>) -> Result<(), String> {
    let mut poe = |k: &str, val: Option<String>| {
        // Sem valor, herda do ambiente do host (como o Compose); sem nada lá, não define.
        if let Some(val) = val.or_else(|| std::env::var(k).ok()) {
            env.retain(|(x, _)| x != k);
            env.push((k.to_string(), val));
        }
    };
    match v {
        Valor::Mapa(m) => {
            for (k, val) in m {
                let t = escalar(val, &format!("environment.{k}"))?;
                poe(k, (!t.is_empty()).then(|| t.to_string()));
            }
        }
        Valor::Lista(l) => {
            for x in l {
                let t = escalar(x, "environment")?;
                match t.split_once('=') {
                    Some((k, val)) if !k.is_empty() => poe(k, Some(val.to_string())),
                    None if !t.is_empty() => poe(t, None),
                    _ => return Err(format!("environment: item invalido: {t}")),
                }
            }
        }
        Valor::Escalar(_) => return Err("environment: esperava mapa ou lista".to_string()),
    }
    Ok(())
}

fn eh_caminho_do_host(s: &str) -> bool {
    let b = s.as_bytes();
    s.starts_with(['/', '.', '~', '\\'])
        || s.contains(['/', '\\'])
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// Forma curta: `origem:destino[:modo]`; a origem pode ter letra de unidade (`D:\dados`).
fn volume_curto(s: &str) -> Result<VolumeDecl, String> {
    let mut partes: Vec<String> = Vec::new();
    for p in s.split(':') {
        let so_um = partes.len() == 1;
        match partes.last_mut() {
            // `D` seguido de `\dados` ou `/dados`: a letra de unidade volta para o caminho.
            Some(ant)
                if so_um
                    && ant.len() == 1
                    && ant.as_bytes()[0].is_ascii_alphabetic()
                    && p.starts_with(['\\', '/']) =>
            {
                ant.push(':');
                ant.push_str(p);
            }
            _ => partes.push(p.to_string()),
        }
    }
    let (origem, destino, modo) = match partes.as_slice() {
        [o, d] => (o, d, ""),
        [o, d, m] => (o, d, m.as_str()),
        _ => return Err(format!("volumes: formato invalido: {s}")),
    };
    // Sem barra nem unidade, a origem é o nome de um volume gerenciado pelo Elfo.
    let origem = if eh_caminho_do_host(origem) {
        origem.clone()
    } else {
        crate::loja::volume(origem)?.to_string_lossy().into_owned()
    };
    if !destino.starts_with('/') {
        return Err(format!("volumes: {s}: o destino precisa ser absoluto"));
    }
    let mut ro = false;
    for m in modo.split(',').filter(|m| !m.is_empty()) {
        match m {
            "ro" => ro = true,
            "rw" => ro = false,
            outro => return Err(format!("volumes: {s}: modo nao suportado: {outro}")),
        }
    }
    Ok(VolumeDecl {
        guest: destino.clone(),
        host: origem,
        somente_leitura: ro,
        cache: Cache::Direct,
    })
}

/// `cache` do volume (extensão Elfo): `direct`, um tamanho, ou `{size, storage, path}`.
fn cache(v: &Valor) -> Result<Cache, String> {
    match v {
        Valor::Escalar(s) if s == "direct" => Ok(Cache::Direct),
        Valor::Escalar(s) => Ok(Cache::Bytes {
            bytes: tamanho(s).map_err(|e| format!("cache: {e}"))?,
            ram: false,
            path: None,
        }),
        Valor::Mapa(m) => {
            let (mut bytes, mut ram, mut path) = (None, false, None);
            for (k, val) in m {
                let t = escalar(val, &format!("cache.{k}"))?;
                match k.as_str() {
                    "size" => bytes = Some(tamanho(t).map_err(|e| format!("cache: {e}"))?),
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
        Valor::Lista(_) => Err("cache: esperava texto ou mapa".to_string()),
    }
}

/// Forma longa de um volume.
fn volume_longo(m: &[(String, Valor)], m_out: &mut Manifesto) -> Result<(), String> {
    let (mut tipo, mut origem, mut destino, mut ro, mut c) =
        ("volume".to_string(), None, None, false, Cache::Direct);
    for (k, v) in m {
        match k.as_str() {
            "type" => tipo = escalar(v, "volumes.type")?.to_string(),
            "source" => origem = Some(escalar(v, "volumes.source")?.to_string()),
            "target" => destino = Some(escalar(v, "volumes.target")?.to_string()),
            "read_only" => ro = booleano(escalar(v, "volumes.read_only")?)?,
            "cache" => c = cache(v)?,
            outra => return Err(format!("volumes: chave nao suportada: {outra}")),
        }
    }
    let destino = destino.ok_or("volumes: falta target")?;
    if !destino.starts_with('/') {
        return Err(format!("volumes: target {destino}: precisa ser absoluto"));
    }
    match tipo.as_str() {
        "bind" => {
            let host = origem.ok_or("volumes: bind sem source")?;
            m_out.volumes.push(VolumeDecl {
                guest: destino,
                host,
                somente_leitura: ro,
                cache: c,
            });
        }
        "tmpfs" => m_out.tmpfs.push(destino),
        "volume" => {
            let nome = origem.ok_or("volumes: volume sem source")?;
            m_out.volumes.push(VolumeDecl {
                guest: destino,
                host: crate::loja::volume(&nome)?.to_string_lossy().into_owned(),
                somente_leitura: ro,
                cache: c,
            });
        }
        outro => return Err(format!("volumes: type nao suportado: {outro}")),
    }
    Ok(())
}

/// `ports`: (host, convidado). Sem porta publicada o Docker escolhe uma ao acaso; aqui a porta
/// do convidado já vira uma porta livre do host (ver `portas.rs`), então nada a registrar.
fn porta(v: &Valor, saida: &mut Vec<(u16, u16)>) -> Result<(), String> {
    let (publicada, alvo) = match v {
        Valor::Escalar(s) => {
            let s = s.split('/').next().unwrap_or("");
            let p: Vec<&str> = s.split(':').collect();
            match p.as_slice() {
                [a] => (None, a.to_string()),
                [pub_, a] | [_, pub_, a] => (Some(pub_.to_string()), a.to_string()),
                _ => return Err(format!("ports: formato invalido: {s}")),
            }
        }
        Valor::Mapa(m) => {
            let mut alvo = None;
            let mut publicada = None;
            for (k, val) in m {
                match k.as_str() {
                    "target" => alvo = Some(escalar(val, "ports.target")?.to_string()),
                    "published" => publicada = Some(escalar(val, "ports.published")?.to_string()),
                    "protocol" | "host_ip" | "mode" | "name" | "app_protocol" => {}
                    outra => return Err(format!("ports: chave nao suportada: {outra}")),
                }
            }
            (publicada, alvo.ok_or("ports: falta target")?)
        }
        Valor::Lista(_) => return Err("ports: item invalido".to_string()),
    };
    let numero = |t: &str| {
        t.parse::<u16>()
            .ok()
            .filter(|&n| n != 0)
            .ok_or_else(|| format!("ports: porta invalida ou intervalo nao suportado: {t}"))
    };
    let guest = numero(&alvo)?;
    if let Some(p) = publicada.filter(|p| !p.is_empty()) {
        saida.push((numero(&p)?, guest));
    }
    Ok(())
}

/// `networks` do serviço: lista de nomes ou mapa nome -> opções.
fn redes_de(v: &Valor) -> Result<Vec<String>, String> {
    match v {
        Valor::Lista(l) => l
            .iter()
            .map(|x| escalar(x, "networks").map(str::to_string))
            .collect(),
        Valor::Mapa(m) => Ok(m.iter().map(|(k, _)| k.clone()).collect()),
        Valor::Escalar(_) => Err("networks: esperava lista ou mapa".to_string()),
    }
}

/// `healthcheck` do serviço.
fn saude_de(v: &Valor, r: &mut Manifesto) -> Result<(), String> {
    use crate::saude::{Saude, duracao};
    let m = v.mapa().ok_or("healthcheck: esperava um mapa")?;
    let mut s = Saude::novo(Vec::new());
    let mut teste = None;
    for (k, val) in m {
        let t = |onde: &str| escalar(val, onde).map(str::to_string);
        match k.as_str() {
            "test" => {
                let lista = match val {
                    Valor::Escalar(t) => vec!["CMD-SHELL".to_string(), t.clone()],
                    Valor::Lista(l) => l
                        .iter()
                        .map(|x| escalar(x, "healthcheck.test").map(str::to_string))
                        .collect::<Result<_, _>>()?,
                    Valor::Mapa(_) => return Err("healthcheck.test invalido".to_string()),
                };
                teste = Some(Saude::teste_de(&lista)?);
            }
            "interval" => s.intervalo = duracao(&t("healthcheck.interval")?)?,
            "timeout" => s.tempo = duracao(&t("healthcheck.timeout")?)?,
            "start_period" => s.inicio = duracao(&t("healthcheck.start_period")?)?,
            "start_interval" => {
                duracao(&t("healthcheck.start_interval")?)?;
            }
            "retries" => {
                s.tentativas = t("healthcheck.retries")?
                    .parse()
                    .map_err(|_| "healthcheck.retries invalido".to_string())?;
            }
            "disable" => r.saude_off = t("healthcheck.disable")? == "true",
            outra => return Err(format!("healthcheck: chave nao suportada: {outra}")),
        }
    }
    match teste {
        Some(None) => r.saude_off = true,
        Some(Some(t)) if !r.saude_off => {
            s.teste = t;
            r.saude = Some(s);
        }
        None if !r.saude_off => return Err("healthcheck: falta test".to_string()),
        _ => {}
    }
    Ok(())
}

fn tmpfs_de(v: &Valor, out: &mut Manifesto) -> Result<(), String> {
    let itens: Vec<&Valor> = match v {
        Valor::Lista(l) => l.iter().collect(),
        Valor::Escalar(_) => vec![v],
        Valor::Mapa(_) => return Err("tmpfs: esperava texto ou lista".to_string()),
    };
    for i in itens {
        let t = escalar(i, "tmpfs")?;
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

fn servico(m: &[(String, Valor)]) -> Result<Manifesto, String> {
    let mut r = Manifesto::default();
    for (k, v) in m {
        match k.as_str() {
            "image" => r.imagem = escalar(v, k)?.to_string(),
            "container_name" | "hostname" => {
                escalar(v, k)?;
            }
            "entrypoint" => r.entrypoint = comando(v, k)?,
            "command" => r.cmd = comando(v, k)?,
            "working_dir" => {
                let t = escalar(v, k)?;
                if !t.starts_with('/') {
                    return Err("working_dir: precisa ser absoluto".to_string());
                }
                r.workdir = t.to_string();
            }
            "environment" => ambiente(v, &mut r.env)?,
            "user" => {
                r.user = escalar(v, k)?.to_string();
            }
            "volumes" => {
                let itens = v.lista().ok_or("volumes: esperava uma lista")?;
                for i in itens {
                    match i {
                        Valor::Escalar(s) => {
                            let d = volume_curto(s)?;
                            r.volumes.push(d);
                        }
                        Valor::Mapa(mm) => volume_longo(mm, &mut r)?,
                        Valor::Lista(_) => return Err("volumes: item invalido".to_string()),
                    }
                }
            }
            "tmpfs" => tmpfs_de(v, &mut r)?,
            "mem_limit" => {
                r.memoria = Some(tamanho(escalar(v, k)?).map_err(|e| format!("mem_limit: {e}"))?)
            }
            "pids_limit" => {
                let t = escalar(v, k)?;
                r.processos = match t.parse::<i64>() {
                    Ok(-1) => None,
                    Ok(n) if n > 0 => {
                        Some(u32::try_from(n).map_err(|_| format!("pids_limit: {t}"))?)
                    }
                    _ => return Err(format!("pids_limit: numero invalido: {t}")),
                };
            }
            "ports" => {
                for p in v.lista().ok_or("ports: esperava uma lista")? {
                    porta(p, &mut r.portas)?;
                }
            }
            "networks" => r.redes = redes_de(v)?,
            "restart" => r.reinicio = crate::saude::Reinicio::parse(escalar(v, k)?)?,
            "healthcheck" => saude_de(v, &mut r)?,
            "network_mode" => {
                r.rede = match escalar(v, k)? {
                    "none" => Rede::Nenhuma,
                    "bridge" | "default" => Rede::Bridge,
                    "host" => Rede::Host,
                    outro => return Err(format!("network_mode: {outro} nao suportado")),
                }
            }
            x if x.starts_with("x-") => {}
            outra => return Err(format!("chave do servico ainda nao suportada: {outra}")),
        }
    }
    Ok(r)
}

/// Lê um arquivo do Compose com um único serviço.
pub fn parse(texto: &str) -> Result<Manifesto, String> {
    let raiz = yaml::parse(texto).map_err(|e| format!("compose: {e}"))?;
    let Some(topo) = raiz.mapa() else {
        return Err("compose: esperava um mapa no topo".to_string());
    };
    let mut servicos = None;
    let mut internas: Vec<&str> = Vec::new();
    let mut conhecidas: Vec<&str> = Vec::new();
    for (k, v) in topo {
        match k.as_str() {
            "services" => servicos = Some(v),
            "networks" => {
                for (nome, o) in v.mapa().ok_or("networks: esperava um mapa")? {
                    conhecidas.push(nome);
                    let interna = o.mapa().is_some_and(|m| {
                        m.iter().any(|(c, x)| {
                            c == "internal" && matches!(x, Valor::Escalar(t) if t == "true")
                        })
                    });
                    if interna {
                        internas.push(nome);
                    }
                }
            }
            "version" | "name" | "volumes" => {}
            x if x.starts_with("x-") => {}
            outra => {
                return Err(format!(
                    "compose: chave do topo ainda nao suportada: {outra}"
                ));
            }
        }
    }
    let servicos = servicos
        .and_then(Valor::mapa)
        .ok_or("compose: falta a chave services")?;
    match servicos {
        [(nome, v)] => {
            let m = v
                .mapa()
                .ok_or_else(|| format!("compose: servico {nome}: esperava um mapa"))?;
            let mut r = servico(m).map_err(|e| format!("compose: servico {nome}: {e}"))?;
            if let Some(x) = r
                .redes
                .iter()
                .find(|x| *x != "default" && !conhecidas.contains(&x.as_str()))
            {
                return Err(format!(
                    "compose: servico {nome}: a rede {x} nao foi declarada em networks"
                ));
            }
            // Com mais de uma rede basta uma externa para o contêiner chegar à internet.
            if r.rede == Rede::Bridge
                && !r.redes.is_empty()
                && r.redes.iter().all(|x| internas.contains(&x.as_str()))
            {
                r.rede = Rede::Interna;
            }
            Ok(r)
        }
        [] => Err("compose: nenhum servico".to_string()),
        _ => Err("compose: so um servico por vez e suportado".to_string()),
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn servico_completo() {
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
        assert!(m.volumes[0].somente_leitura && !m.volumes[1].somente_leitura);
        assert_eq!(m.volumes[1].host, "./out");
        assert!(m.volumes[2].somente_leitura);
        assert_eq!(
            m.volumes[2].cache,
            Cache::Bytes {
                bytes: 256 << 20,
                ram: false,
                path: None
            }
        );
        assert_eq!(m.tmpfs, ["/tmp"]);
        assert_eq!(m.memoria, Some(512 << 20));
        assert_eq!(m.processos, Some(8));
        assert_eq!((m.imagem.as_str(), m.user.as_str()), ("app:1", "nonroot"));
        assert!(m.avisos.is_empty(), "{:?}", m.avisos);
        assert_eq!(m.portas, [(8080, 80), (90, 90)]);
        assert_eq!(m.argv(&[]), ["/bin/app", "--x", "a", "b c"]);
        assert_eq!(m.argv(&["z".into()]), ["/bin/app", "--x", "z"]);
    }

    #[test]
    fn unidade_do_windows_na_forma_curta() {
        let m = parse("services:\n  a:\n    command: x\n    volumes:\n      - D:\\dados:/d\n      - E:/x:/y:rw\n").unwrap();
        assert_eq!(m.volumes[0].host, "D:\\dados");
        assert_eq!(m.volumes[1].host, "E:/x");
    }

    #[test]
    fn cache_em_forma_de_mapa() {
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
    fn volume_nomeado_vira_pasta_da_loja() {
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
    fn redes_internas_e_modo_none() {
        let t = |s: &str| parse(s).expect("parse").rede;
        assert_eq!(t("services:\n  a:\n    command: x\n"), Rede::Bridge);
        assert_eq!(
            t("services:\n  a:\n    command: x\n    network_mode: none\n"),
            Rede::Nenhuma
        );
        assert_eq!(
            t("services:\n  a:\n    command: x\n    network_mode: host\n"),
            Rede::Host
        );
        let base = "networks:\n  fora: {}\n  dentro:\n    internal: true\nservices:\n  a:\n    command: x\n    networks:\n";
        assert_eq!(t(&format!("{base}      - dentro\n")), Rede::Interna);
        assert_eq!(
            t(&format!("{base}      - dentro\n      - fora\n")),
            Rede::Bridge
        );
    }

    #[test]
    fn compose_recusa_erros() {
        for ruim in [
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
            assert!(parse(ruim).is_err(), "{ruim}");
        }
    }
}
