//! `build` de um Dockerfile. O sistema de arquivos de cada estágio fica em memória; `RUN` roda o
//! próprio Elfo sobre ele (sem AppContainer, como o build do Docker roda como root) e o que o
//! processo deixou na RAM volta como o novo estado. O resultado é uma imagem de uma só camada.

use crate::files::{S_IFDIR, S_IFMT, S_IFREG};
use crate::imagem::{self, Config, No};
use crate::loja;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type Nos = BTreeMap<String, No>;

#[derive(Clone)]
struct Estagio {
    nome: Option<String>,
    nos: Nos,
    cfg: Config,
    shell: Vec<String>,
    /// ARG e ENV visíveis (ENV vence).
    args: BTreeMap<String, String>,
}

pub struct Pedido<'a> {
    pub texto: &'a str,
    pub contexto: &'a Path,
    pub args: Vec<(String, String)>,
    pub alvo: Option<String>,
}

/// Junta linhas com `\` no fim e descarta comentários e linhas vazias.
fn instrucoes(texto: &str) -> Vec<(String, String)> {
    let mut saida = Vec::new();
    let mut atual = String::new();
    for linha in texto.lines() {
        let l = linha.trim_end();
        if atual.is_empty() && (l.trim().is_empty() || l.trim_start().starts_with('#')) {
            continue;
        }
        if !atual.is_empty() && l.trim_start().starts_with('#') {
            continue;
        }
        if let Some(sem) = l.strip_suffix('\\') {
            atual.push_str(sem);
            atual.push(' ');
            continue;
        }
        atual.push_str(l);
        let t = atual.trim().to_string();
        atual.clear();
        let (p, r) = t.split_once(char::is_whitespace).unwrap_or((&t, ""));
        saida.push((p.to_uppercase(), r.trim().to_string()));
    }
    if !atual.trim().is_empty() {
        let t = atual.trim().to_string();
        let (p, r) = t.split_once(char::is_whitespace).unwrap_or((&t, ""));
        saida.push((p.to_uppercase(), r.trim().to_string()));
    }
    saida
}

/// Expande `$VAR`, `${VAR}`, `${VAR:-x}` e `${VAR:+x}`.
fn expande(s: &str, vars: &BTreeMap<String, String>) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut o = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\\' && c.get(i + 1) == Some(&'$') {
            o.push('$');
            i += 2;
        } else if c[i] == '$' && c.get(i + 1) == Some(&'{') {
            let Some(f) = c[i..].iter().position(|&x| x == '}') else {
                o.push(c[i]);
                i += 1;
                continue;
            };
            let dentro: String = c[i + 2..i + f].iter().collect();
            let (nome, modo, alt) = if let Some((n, a)) = dentro.split_once(":-") {
                (n, 1, a)
            } else if let Some((n, a)) = dentro.split_once(":+") {
                (n, 2, a)
            } else {
                (dentro.as_str(), 0, "")
            };
            let v = vars.get(nome).filter(|v| !v.is_empty());
            match (modo, v) {
                (1, None) => o.push_str(&expande(alt, vars)),
                (2, Some(_)) => o.push_str(&expande(alt, vars)),
                (2, None) => {}
                (_, Some(v)) => o.push_str(v),
                _ => {}
            }
            i += f + 1;
        } else if c[i] == '$' && c.get(i + 1).is_some_and(|x| x.is_alphabetic() || *x == '_') {
            let mut j = i + 1;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') {
                j += 1;
            }
            let nome: String = c[i + 1..j].iter().collect();
            o.push_str(vars.get(&nome).map_or("", String::as_str));
            i = j;
        } else {
            o.push(c[i]);
            i += 1;
        }
    }
    o
}

/// Divide em palavras respeitando aspas simples, duplas e barra invertida.
fn divide(s: &str) -> Vec<String> {
    let mut v = Vec::new();
    let mut p = String::new();
    let mut tem = false;
    let mut aspa: Option<char> = None;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match (aspa, c) {
            (None, '\'' | '"') => {
                aspa = Some(c);
                tem = true;
            }
            (Some(q), x) if x == q => aspa = None,
            (Some('\''), x) => p.push(x),
            (_, '\\') => {
                if let Some(n) = it.next() {
                    p.push(n);
                }
                tem = true;
            }
            (None, x) if x.is_whitespace() => {
                if tem || !p.is_empty() {
                    v.push(std::mem::take(&mut p));
                    tem = false;
                }
            }
            (_, x) => p.push(x),
        }
    }
    if tem || !p.is_empty() {
        v.push(p);
    }
    v
}

/// Forma exec (`["a","b"]`) ou shell.
fn comando(r: &str, shell: &[String]) -> Vec<String> {
    if r.starts_with('[')
        && let Ok(v) = serde_json::from_str::<Vec<String>>(r)
    {
        return v;
    }
    let mut c = shell.to_vec();
    c.push(r.to_string());
    c
}

/// `HEALTHCHECK [--interval=..] [--timeout=..] [--start-period=..] [--retries=N] CMD ...` ou `NONE`.
fn healthcheck(resto: &str, shell: &[String]) -> Result<Option<crate::saude::Saude>, String> {
    use crate::saude::{Saude, duracao};
    let mut r = resto.trim();
    if r == "NONE" {
        return Ok(None);
    }
    let mut s = Saude::novo(Vec::new());
    while let Some(f) = r.strip_prefix("--") {
        let (opcao, depois) = f
            .split_once(char::is_whitespace)
            .ok_or("HEALTHCHECK sem CMD")?;
        let (k, v) = opcao
            .split_once('=')
            .ok_or("HEALTHCHECK: opcao sem valor")?;
        match k {
            "interval" => s.intervalo = duracao(v)?,
            "timeout" => s.tempo = duracao(v)?,
            "start-period" => s.inicio = duracao(v)?,
            "start-interval" => {
                duracao(v)?;
            }
            "retries" => s.tentativas = v.parse().map_err(|_| "HEALTHCHECK: --retries invalido")?,
            _ => return Err(format!("HEALTHCHECK: opcao desconhecida: --{k}")),
        }
        r = depois.trim_start();
    }
    let cmd = r
        .strip_prefix("CMD")
        .ok_or("HEALTHCHECK precisa de CMD ou NONE")?
        .trim();
    if cmd.is_empty() {
        return Err("HEALTHCHECK CMD sem comando".to_string());
    }
    s.teste = comando(cmd, shell);
    Ok(Some(s))
}

fn pai(c: &str) -> &str {
    match c.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &c[..i],
    }
}

fn dirs_ate(nos: &mut Nos, caminho: &str) {
    let mut acc = String::new();
    for p in caminho.split('/').filter(|p| !p.is_empty()) {
        acc.push('/');
        acc.push_str(p);
        nos.entry(acc.clone()).or_insert(No {
            caminho: acc.clone(),
            mode: S_IFDIR | 0o755,
            uid: 0,
            gid: 0,
            dados: Vec::new(),
        });
    }
}

fn poe(nos: &mut Nos, caminho: &str, mode: u32, uid: u32, gid: u32, dados: Vec<u8>) {
    dirs_ate(nos, pai(caminho));
    nos.insert(
        caminho.to_string(),
        No {
            caminho: caminho.to_string(),
            mode,
            uid,
            gid,
            dados,
        },
    );
}

fn normaliza(c: &str) -> String {
    let mut p: Vec<&str> = Vec::new();
    for x in c.split('/') {
        match x {
            "" | "." => {}
            ".." => {
                p.pop();
            }
            x => p.push(x),
        }
    }
    format!("/{}", p.join("/"))
}

/// `*`, `?` e (com `**`) qualquer coisa; sem `**` o `*` não atravessa `/`.
fn casa(pad: &[char], s: &[char]) -> bool {
    match pad.first() {
        None => s.is_empty(),
        Some('*') if pad.get(1) == Some(&'*') => {
            let resto = if pad.get(2) == Some(&'/') {
                &pad[3..]
            } else {
                &pad[2..]
            };
            (0..=s.len()).any(|i| casa(resto, &s[i..]))
        }
        Some('*') => (0..=s.len())
            .take_while(|&i| i == 0 || s[i - 1] != '/')
            .any(|i| casa(&pad[1..], &s[i..])),
        Some('?') => !s.is_empty() && s[0] != '/' && casa(&pad[1..], &s[1..]),
        Some(c) => s.first() == Some(c) && casa(&pad[1..], &s[1..]),
    }
}

fn casa_texto(pad: &str, s: &str) -> bool {
    casa(
        &pad.chars().collect::<Vec<_>>(),
        &s.chars().collect::<Vec<_>>(),
    )
}

struct Ignora(Vec<(bool, String)>);

impl Ignora {
    fn le(contexto: &Path) -> Ignora {
        let t = std::fs::read_to_string(contexto.join(".dockerignore")).unwrap_or_default();
        Ignora(
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| match l.strip_prefix('!') {
                    Some(r) => (true, r.trim_matches('/').to_string()),
                    None => (false, l.trim_matches('/').to_string()),
                })
                .collect(),
        )
    }

    /// O último padrão que casa com o caminho (ou com um de seus pais) decide.
    fn vale(&self, rel: &str) -> bool {
        let mut ignorado = false;
        for (nega, pad) in &self.0 {
            let mut p = rel;
            loop {
                if casa_texto(pad, p) {
                    ignorado = !nega;
                    break;
                }
                match p.rfind('/') {
                    Some(i) => p = &p[..i],
                    None => break,
                }
            }
        }
        ignorado
    }
}

fn eh_executavel(dados: &[u8]) -> bool {
    dados.starts_with(b"#!") || dados.starts_with(b"\x7fELF")
}

/// Copia a pasta ou o arquivo do host para o estágio. `dest_dir`: o destino é uma pasta.
fn copia_do_host(
    nos: &mut Nos,
    origem: &Path,
    rel: &str,
    dest: &str,
    dono: (u32, u32),
    ign: &Ignora,
) -> Result<(), String> {
    let meta = std::fs::metadata(origem).map_err(|e| format!("{}: {e}", origem.display()))?;
    if meta.is_dir() {
        dirs_ate(nos, dest);
        if let Some(n) = nos.get_mut(dest) {
            n.uid = dono.0;
            n.gid = dono.1;
        }
        let mut filhos: Vec<_> = std::fs::read_dir(origem)
            .map_err(|e| format!("{}: {e}", origem.display()))?
            .filter_map(Result::ok)
            .collect();
        filhos.sort_by_key(std::fs::DirEntry::file_name);
        for f in filhos {
            let nome = f.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() {
                nome.clone()
            } else {
                format!("{rel}/{nome}")
            };
            if ign.vale(&r) {
                continue;
            }
            copia_do_host(
                nos,
                &f.path(),
                &r,
                &format!("{}/{nome}", dest.trim_end_matches('/')),
                dono,
                ign,
            )?;
        }
    } else {
        let dados = std::fs::read(origem).map_err(|e| format!("{}: {e}", origem.display()))?;
        let modo = if eh_executavel(&dados) { 0o755 } else { 0o644 };
        poe(nos, dest, S_IFREG | modo, dono.0, dono.1, dados);
    }
    Ok(())
}

/// Copia de outro estágio ou imagem: o nó e tudo o que está sob ele.
fn copia_de_nos(
    destino: &mut Nos,
    de: &Nos,
    src: &str,
    dest: &str,
    dono: Option<(u32, u32)>,
) -> Result<(), String> {
    let src = normaliza(src);
    let raiz = de.get(&src);
    if raiz.is_none() && src != "/" {
        return Err(format!("COPY --from: {src} nao existe"));
    }
    let eh_dir = src == "/" || raiz.is_some_and(|n| n.mode & S_IFMT == S_IFDIR);
    if !eh_dir {
        let n = raiz.expect("existe");
        poe(
            destino,
            dest,
            n.mode,
            dono.map_or(n.uid, |d| d.0),
            dono.map_or(n.gid, |d| d.1),
            n.dados.clone(),
        );
        return Ok(());
    }
    dirs_ate(destino, dest);
    let prefixo = if src == "/" {
        "/".to_string()
    } else {
        format!("{src}/")
    };
    for (c, n) in de.range(prefixo.clone()..) {
        let Some(resto) = c.strip_prefix(&prefixo) else {
            break;
        };
        let novo = format!("{}/{resto}", dest.trim_end_matches('/'));
        poe(
            destino,
            &novo,
            n.mode,
            dono.map_or(n.uid, |d| d.0),
            dono.map_or(n.gid, |d| d.1),
            n.dados.clone(),
        );
    }
    Ok(())
}

/// Resolve `--chown=usuario:grupo` (número ou nome do /etc/passwd e /etc/group do estágio).
fn resolve_dono(nos: &Nos, s: &str) -> Result<(u32, u32), String> {
    let (u, g) = s.split_once(':').unwrap_or((s, s));
    let busca = |arq: &str, nome: &str| -> Result<u32, String> {
        if let Ok(n) = nome.parse() {
            return Ok(n);
        }
        let t = nos
            .get(arq)
            .map(|n| String::from_utf8_lossy(&n.dados).into_owned())
            .unwrap_or_default();
        t.lines()
            .filter_map(|l| {
                let c: Vec<&str> = l.split(':').collect();
                (c.first() == Some(&nome)).then(|| c.get(2)?.parse().ok())?
            })
            .next()
            .ok_or_else(|| format!("{nome}: nao existe em {arq}"))
    };
    let uid = busca("/etc/passwd", u)?;
    let gid = if s.contains(':') || u.parse::<u32>().is_err() {
        busca("/etc/group", g).or(Ok::<u32, String>(uid))?
    } else {
        uid
    };
    Ok((uid, gid))
}

fn lista_com_glob(contexto: &Path, padrao: &str) -> Vec<String> {
    let comps: Vec<&str> = padrao
        .trim_start_matches("./")
        .split('/')
        .filter(|c| !c.is_empty())
        .collect();
    let mut atuais = vec![String::new()];
    for c in comps {
        let mut prox = Vec::new();
        for base in &atuais {
            if c.contains(['*', '?']) {
                if let Ok(rd) = std::fs::read_dir(contexto.join(base)) {
                    let mut nomes: Vec<String> = rd
                        .filter_map(Result::ok)
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect();
                    nomes.sort();
                    for n in nomes {
                        if casa_texto(c, &n) {
                            prox.push(if base.is_empty() {
                                n
                            } else {
                                format!("{base}/{n}")
                            });
                        }
                    }
                }
            } else {
                prox.push(if base.is_empty() {
                    c.to_string()
                } else {
                    format!("{base}/{c}")
                });
            }
        }
        atuais = prox;
    }
    atuais
}

fn carrega_imagem(nome: &str) -> Result<(Nos, Config), String> {
    let caminho = match loja::acha_imagem(nome) {
        Some(p) => p,
        None => {
            eprintln!("[loader] {nome} nao esta na loja: baixando");
            crate::registro::pull(nome)?;
            loja::acha_imagem(nome).ok_or("a imagem baixada sumiu da loja")?
        }
    };
    let img = imagem::le(&caminho)?;
    Ok((
        img.entradas
            .into_iter()
            .map(|n| (n.caminho.clone(), n))
            .collect(),
        img.config,
    ))
}

fn extrai_tar(nos: &mut Nos, dados: &[u8], dest: &str) -> Result<(), String> {
    let bruto = imagem::descomprime(dados)?;
    let itens = crate::tar::le(&bruto)?;
    let mut mapa = Nos::new();
    imagem::aplica_camada(&itens, &mut mapa)?;
    dirs_ate(nos, dest);
    for (c, n) in mapa {
        let novo = format!("{}{}", dest.trim_end_matches('/'), c);
        poe(nos, &novo, n.mode, n.uid, n.gid, n.dados);
    }
    Ok(())
}

static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// `RUN`: o Elfo roda o comando sobre o estágio e o que ficou na RAM vira o estado novo.
fn roda(e: &mut Estagio, args: Vec<String>) -> Result<(), String> {
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = loja::casa()
        .join("tmp")
        .join(format!("build-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|er| format!("{}: {er}", dir.display()))?;
    let mut cfg = e.cfg.clone();
    cfg.entrypoint = args;
    cfg.cmd = Vec::new();
    for (k, v) in &e.args {
        if !cfg.env.iter().any(|(c, _)| c == k) {
            cfg.env.push((k.clone(), v.clone()));
        }
    }
    let nos: Vec<No> = e.nos.values().cloned().collect();
    let img = dir.join("img.tar");
    let saida = dir.join("camada.tar");
    std::fs::write(&img, imagem::empacota(&imagem::camada_de(&nos), &cfg, None))
        .map_err(|er| er.to_string())?;
    let exe = std::env::current_exe().map_err(|er| er.to_string())?;
    let status = std::process::Command::new(exe)
        .arg("run")
        .arg(&img)
        .env("ELFO_SANDBOX", "0")
        .env("ELFO_DUMP", &saida)
        .status()
        .map_err(|er| format!("RUN: {er}"))?;
    let resultado = (|| {
        if !status.success() {
            return Err(format!(
                "RUN: o comando terminou com {}",
                status.code().unwrap_or(-1)
            ));
        }
        let camada = std::fs::read(&saida).map_err(|er| format!("RUN: sem resultado ({er})"))?;
        let itens = crate::tar::le(&camada)?;
        let mut novo = Nos::new();
        imagem::aplica_camada(&itens, &mut novo)?;
        for (c, n) in &e.nos {
            if c == "/dev" || c == "/proc" || c.starts_with("/dev/") || c.starts_with("/proc/") {
                novo.insert(c.clone(), n.clone());
            }
        }
        e.nos = novo;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    resultado
}

/// Executa o Dockerfile e devolve a imagem (tar) do estágio final.
pub fn constroi(p: &Pedido, nome: Option<&str>) -> Result<Vec<u8>, String> {
    let ins = instrucoes(p.texto);
    let ign = Ignora::le(p.contexto);
    let mut globais: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in &p.args {
        globais.insert(k.clone(), v.clone());
    }
    let mut estagios: Vec<Estagio> = Vec::new();
    let mut atual: Option<Estagio> = None;
    let mut parou = false;
    let achado = |estagios: &[Estagio], atual: &Option<Estagio>, ref_: &str| -> Option<Nos> {
        if let Ok(i) = ref_.parse::<usize>() {
            return estagios.get(i).map(|s| s.nos.clone());
        }
        estagios
            .iter()
            .chain(atual.iter())
            .find(|s| s.nome.as_deref() == Some(ref_))
            .map(|s| s.nos.clone())
    };
    for (num, (inst, resto)) in ins.iter().enumerate() {
        let ctx = |e: String| format!("Dockerfile, instrucao {} ({inst}): {e}", num + 1);
        if inst == "ARG" && atual.is_none() {
            let (k, d) = resto.split_once('=').unwrap_or((resto, ""));
            globais
                .entry(k.trim().to_string())
                .or_insert_with(|| d.trim().to_string());
            continue;
        }
        if inst == "FROM" {
            if let Some(s) = atual.take() {
                let alvo_ok = p
                    .alvo
                    .as_deref()
                    .is_some_and(|a| s.nome.as_deref() == Some(a));
                estagios.push(s);
                if alvo_ok {
                    parou = true;
                    break;
                }
            }
            let ex = expande(resto, &globais);
            let mut pal = divide(&ex);
            pal.retain(|x| !x.starts_with("--platform"));
            let (base, nome_est) = match pal.as_slice() {
                [b] => (b.clone(), None),
                [b, a, n] if a.eq_ignore_ascii_case("as") => (b.clone(), Some(n.clone())),
                _ => return Err(ctx("FROM invalido".into())),
            };
            let (nos, cfg) = if base == "scratch" {
                (Nos::new(), Config::default())
            } else if let Some(n) = achado(&estagios, &None, &base) {
                let c = estagios
                    .iter()
                    .find(|s| s.nome.as_deref() == Some(&base))
                    .map(|s| s.cfg.clone())
                    .unwrap_or_default();
                (n, c)
            } else {
                carrega_imagem(&base).map_err(&ctx)?
            };
            let mut args = globais.clone();
            for (k, v) in &cfg.env {
                args.insert(k.clone(), v.clone());
            }
            atual = Some(Estagio {
                nome: nome_est,
                nos,
                cfg,
                shell: vec!["/bin/sh".into(), "-c".into()],
                args,
            });
            continue;
        }
        let Some(e) = atual.as_mut() else {
            return Err(ctx("a instrucao vem antes do primeiro FROM".into()));
        };
        match inst.as_str() {
            "ARG" => {
                let (k, d) = resto.split_once('=').unwrap_or((resto, ""));
                let k = k.trim().to_string();
                let v = globais
                    .get(&k)
                    .cloned()
                    .unwrap_or_else(|| expande(d.trim(), &e.args));
                e.args.insert(k, v);
            }
            "ENV" => {
                let ex = expande(resto, &e.args);
                let pares: Vec<(String, String)> = if ex.contains('=')
                    && !ex
                        .split_whitespace()
                        .next()
                        .is_some_and(|p| !p.contains('='))
                {
                    divide(&ex)
                        .iter()
                        .filter_map(|x| {
                            x.split_once('=')
                                .map(|(k, v)| (k.to_string(), v.to_string()))
                        })
                        .collect()
                } else {
                    let (k, v) = ex
                        .split_once(char::is_whitespace)
                        .ok_or_else(|| ctx("ENV sem valor".into()))?;
                    vec![(k.to_string(), v.trim().to_string())]
                };
                for (k, v) in pares {
                    e.cfg.env.retain(|(c, _)| *c != k);
                    e.cfg.env.push((k.clone(), v.clone()));
                    e.args.insert(k, v);
                }
            }
            "WORKDIR" => {
                let d = expande(resto, &e.args);
                let abs = if d.starts_with('/') {
                    normaliza(&d)
                } else {
                    normaliza(&format!(
                        "{}/{d}",
                        if e.cfg.workdir.is_empty() {
                            "/"
                        } else {
                            &e.cfg.workdir
                        }
                    ))
                };
                dirs_ate(&mut e.nos, &abs);
                e.cfg.workdir = abs;
            }
            "USER" => e.cfg.user = expande(resto, &e.args),
            "CMD" => e.cfg.cmd = comando(resto, &e.shell),
            "ENTRYPOINT" => {
                e.cfg.entrypoint = comando(resto, &e.shell);
                e.cfg.cmd = Vec::new();
            }
            "SHELL" => {
                if let Ok(v) = serde_json::from_str::<Vec<String>>(resto) {
                    e.shell = v;
                }
            }
            "RUN" => {
                let args = comando(resto, &e.shell);
                roda(e, args).map_err(&ctx)?;
            }
            "COPY" | "ADD" => {
                let ex = expande(resto, &e.args);
                let mut pal = divide(&ex);
                let (mut de, mut dono) = (None, None);
                pal.retain(|x| {
                    if let Some(v) = x.strip_prefix("--from=") {
                        de = Some(v.to_string());
                        false
                    } else if let Some(v) = x.strip_prefix("--chown=") {
                        dono = Some(v.to_string());
                        false
                    } else {
                        !x.starts_with("--chmod=") && !x.starts_with("--link")
                    }
                });
                if pal.len() < 2 {
                    return Err(ctx("faltam origem e destino".into()));
                }
                let dest_txt = pal.pop().expect("tem destino");
                let dono = dono
                    .map(|d| resolve_dono(&e.nos, &d))
                    .transpose()
                    .map_err(&ctx)?;
                let base = if e.cfg.workdir.is_empty() {
                    "/"
                } else {
                    &e.cfg.workdir
                };
                let dest = if dest_txt.starts_with('/') {
                    normaliza(&dest_txt)
                } else {
                    normaliza(&format!("{base}/{dest_txt}"))
                };
                let dest_dir = dest_txt.ends_with('/')
                    || e.nos.get(&dest).is_some_and(|n| n.mode & S_IFMT == S_IFDIR)
                    || pal.len() > 1
                    || pal.iter().any(|s| s.contains(['*', '?']));
                if let Some(ref_) = de {
                    let fonte = match achado(&estagios, &atual_clone_nos(e), &ref_) {
                        Some(n) => n,
                        None => carrega_imagem(&ref_).map_err(&ctx)?.0,
                    };
                    for s in &pal {
                        let nome = s.rsplit('/').next().unwrap_or(s);
                        let alvo = if dest_dir {
                            format!("{}/{nome}", dest.trim_end_matches('/'))
                        } else {
                            dest.clone()
                        };
                        copia_de_nos(&mut e.nos, &fonte, s, &alvo, dono).map_err(&ctx)?;
                    }
                } else {
                    for s in &pal {
                        if inst == "ADD" && (s.starts_with("http://") || s.starts_with("https://"))
                        {
                            return Err(ctx(
                                "ADD de URL nao e suportado: baixe o arquivo antes e use COPY"
                                    .into(),
                            ));
                        }
                        let achados = lista_com_glob(p.contexto, s);
                        if achados.is_empty() {
                            return Err(ctx(format!("{s}: nao existe no contexto")));
                        }
                        for rel in achados {
                            if ign.vale(&rel) {
                                return Err(ctx(format!("{rel}: ignorado pelo .dockerignore")));
                            }
                            let origem: PathBuf = p.contexto.join(&rel);
                            let nome = rel.rsplit('/').next().unwrap_or(&rel);
                            let eh_pasta = origem.is_dir();
                            let alvo = if dest_dir && !eh_pasta {
                                format!("{}/{nome}", dest.trim_end_matches('/'))
                            } else {
                                dest.clone()
                            };
                            let tar_local = inst == "ADD"
                                && !eh_pasta
                                && [".tar", ".tar.gz", ".tgz"]
                                    .iter()
                                    .any(|x| nome.ends_with(x));
                            if tar_local {
                                let dados =
                                    std::fs::read(&origem).map_err(|er| ctx(er.to_string()))?;
                                extrai_tar(&mut e.nos, &dados, &dest).map_err(&ctx)?;
                            } else {
                                copia_do_host(
                                    &mut e.nos,
                                    &origem,
                                    &rel,
                                    &alvo,
                                    dono.unwrap_or((0, 0)),
                                    &ign,
                                )
                                .map_err(&ctx)?;
                            }
                        }
                    }
                }
            }
            // Metadados que só descrevem a imagem para quem a roda: aceitos, sem efeito aqui.
            "HEALTHCHECK" => {
                e.cfg.saude = healthcheck(&expande(resto, &e.args), &e.shell).map_err(&ctx)?
            }
            "EXPOSE" | "LABEL" | "VOLUME" | "STOPSIGNAL" | "MAINTAINER" | "ONBUILD" => {}
            outra => return Err(ctx(format!("instrucao desconhecida: {outra}"))),
        }
    }
    let final_ = if parou {
        estagios.pop()
    } else {
        atual.or_else(|| estagios.pop())
    }
    .ok_or("o Dockerfile nao tem FROM")?;
    if let Some(a) = &p.alvo
        && !parou
        && final_.nome.as_deref() != Some(a)
    {
        return Err(format!("--target {a}: estagio inexistente"));
    }
    let nos: Vec<No> = final_.nos.into_values().collect();
    Ok(imagem::empacota(
        &imagem::camada_de(&nos),
        &final_.cfg,
        nome,
    ))
}

fn atual_clone_nos(e: &Estagio) -> Option<Estagio> {
    Some(e.clone())
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn junta_linhas_e_ignora_comentarios() {
        let i = instrucoes("# c\nFROM a\nRUN x \\\n  # no meio\n  y\n\nCMD [\"z\"]\n");
        assert_eq!(
            i,
            vec![
                ("FROM".into(), "a".into()),
                ("RUN".into(), "x    y".into()),
                ("CMD".into(), "[\"z\"]".into())
            ]
        );
    }

    #[test]
    fn expansao_de_variaveis() {
        let v: BTreeMap<String, String> = [("A".to_string(), "1".to_string())].into();
        assert_eq!(expande("$A-${A}-${B:-d}-${A:+s}-\\$A", &v), "1-1-d-s-$A");
    }

    #[test]
    fn palavras_com_aspas() {
        assert_eq!(
            divide("a \"b c\" d\\ e 'f g'"),
            vec!["a", "b c", "d e", "f g"]
        );
    }

    #[test]
    fn dockerignore() {
        let i = Ignora(vec![
            (false, "*.log".into()),
            (false, "node_modules".into()),
            (true, "keep.log".into()),
        ]);
        assert!(
            i.vale("a.log")
                && i.vale("node_modules/x/y")
                && !i.vale("keep.log")
                && !i.vale("src/a.rs")
        );
    }

    #[test]
    fn constroi_de_scratch_com_copy() {
        let dir = std::env::temp_dir().join(format!("elfo-df-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "ola").unwrap();
        std::fs::write(dir.join("sub/b.txt"), "b").unwrap();
        let p = Pedido {
            texto: "FROM scratch\nARG V=7\nENV X=$V\nWORKDIR /app\nCOPY a.txt .\nCOPY sub/ /dados/\nENTRYPOINT [\"/bin/x\"]\nCMD [\"-v\"]\n",
            contexto: &dir,
            args: vec![],
            alvo: None,
        };
        let tar = constroi(&p, Some("t:1")).unwrap();
        let img = imagem::le_bytes(&tar).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(img.config.entrypoint, vec!["/bin/x"]);
        assert_eq!(img.config.cmd, vec!["-v"]);
        assert_eq!(img.config.workdir, "/app");
        assert_eq!(img.config.env, vec![("X".to_string(), "7".to_string())]);
        let achei = |c: &str| {
            img.entradas
                .iter()
                .find(|n| n.caminho == c)
                .map(|n| n.dados.clone())
        };
        assert_eq!(achei("/app/a.txt").unwrap(), b"ola");
        assert_eq!(achei("/dados/b.txt").unwrap(), b"b");
    }
}
