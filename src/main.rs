//! loader: executa um ELF x86-64 estático do Linux dentro do Windows (modo usuário).
//! Uso: `loader <programa> [argumentos...]`. Ativa o trace com `LOADER_TRACE=1`.

mod alu;
mod arvore;
mod compose;
mod cred;
mod dockerfile;
mod elf;
mod exec;
mod files;
mod fsemu;
mod futex;
mod hostfs;
mod image;
mod imagem;
mod json;
mod loader;
mod loja;
mod mem;
mod mm;
mod portas;
mod processo;
mod procfs;
mod ram;
mod registro;
mod regs;
mod rewrite;
mod sandbox;
mod saude;
mod section;
mod sha256;
mod sinais;
mod sites;
mod stack;
mod status;
mod sys;
mod sysv;
mod tar;
mod threads;
mod trace;
mod veh;
mod vizinhos;
mod yaml;

use std::env;
use std::path::Path;
use std::process::exit;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(program) = args.first() else {
        eprintln!(
            "uso: loader <programa> [args...] | build <rootfs> <compose.yml> -o <imagem> | run <imagem> [-f compose.yml] [args...]"
        );
        exit(2);
    };
    // `build` e `run` são subcomandos só quando o primeiro argumento não é um arquivo.
    if program == "build" && !Path::new(program).is_file() {
        exit(comando_build(&args[1..]));
    }
    if let ("ps" | "inspect" | "stop", false) = (program.as_str(), Path::new(program).is_file()) {
        exit(match (program.as_str(), &args[1..]) {
            ("ps", []) => status::ps(),
            ("inspect", [id]) => status::inspect(id),
            ("stop", [id]) => status::stop(id),
            _ => {
                eprintln!("usage: loader ps | inspect <id> | stop <id>");
                2
            }
        });
    }
    if matches!(program.as_str(), "load" | "pull" | "images") && !Path::new(program).is_file() {
        exit(comando_loja(program, &args[1..]));
    }
    if program == "run"
        && !Path::new(program).is_file()
        && env::var_os(saude::VAR_SUPERVISIONADO).is_none()
        && let Ok(e) = imagem::Entrada::analisa(&args[1..])
        && let Ok(Some(c)) = e.compose()
        && c.reinicio != saude::Reinicio::Nunca
    {
        let image = e.imagem.clone().unwrap_or_else(|| c.imagem.clone());
        status::register(&image, &format!("{:?}", c.reinicio));
        let code = saude::supervise(&args[1..], c.reinicio);
        status::unregister();
        exit(code);
    }
    let imagem = if program == "run" && !Path::new(program).is_file() {
        match prepara_imagem(&args[1..]) {
            Ok(i) => Some(i),
            Err(e) => {
                eprintln!("[loader] {e}");
                exit(1);
            }
        }
    } else {
        None
    };
    if let Some((_, m, _)) = imagem.as_ref() {
        for a in &m.avisos {
            eprintln!("[loader] aviso: {a}");
        }
    }
    if sandbox::pedido() {
        match sandbox::executar_filho() {
            Ok(codigo) => exit(codigo as i32),
            Err(e) => {
                eprintln!("[loader] {e}");
                exit(1);
            }
        }
    }
    if env::var_os("LOADER_TRACE").is_some() {
        trace::enable();
    }
    // `run` só retorna em erro (Ok carrega Infallible), então o único caso é Err.
    let Err(e) = match &imagem {
        Some((img, m, extra)) => loader::run_imagem(img, m, extra),
        None => loader::run(Path::new(program), &args),
    };
    eprintln!("[loader] {e}");
    exit(1);
}

/// `load <tar> [-t nome]`, `pull <nome>` e `images`.
fn comando_loja(cmd: &str, a: &[String]) -> i32 {
    let r = match (cmd, a) {
        ("load", [tar]) => loja::carrega(Path::new(tar), None),
        ("load", [tar, t, nome]) if t == "-t" => loja::carrega(Path::new(tar), Some(nome)),
        ("pull", [nome]) => registro::pull(nome).map(|n| vec![n]),
        ("images", []) => loja::lista().map(|v| {
            v.iter().for_each(|n| println!("{n}"));
            Vec::new()
        }),
        _ => {
            eprintln!("uso: loader load <tar> [-t nome] | pull <nome> | images");
            return 2;
        }
    };
    match r {
        Ok(nomes) => {
            nomes.iter().for_each(|n| eprintln!("[loader] imagem {n}"));
            0
        }
        Err(e) => {
            eprintln!("[loader] {e}");
            1
        }
    }
}

/// `build -t nome [-f Dockerfile] [-o saida] [--build-arg K=V] [--target estagio] <contexto>`.
fn comando_dockerfile(a: &[String]) -> i32 {
    let (mut nome, mut arquivo, mut saida, mut alvo) = (None, None, None, None);
    let mut args = Vec::new();
    let mut contexto = None;
    let mut it = a.iter();
    while let Some(x) = it.next() {
        let mut valor = |n: &str| it.next().cloned().ok_or(format!("{n} precisa de um valor"));
        let r = match x.as_str() {
            "-t" => valor("-t").map(|v| nome = Some(v)),
            "-f" => valor("-f").map(|v| arquivo = Some(v)),
            "-o" => valor("-o").map(|v| saida = Some(v)),
            "--target" => valor("--target").map(|v| alvo = Some(v)),
            "--build-arg" => valor("--build-arg").map(|v| {
                let (k, val) = v.split_once('=').unwrap_or((&v, ""));
                args.push((k.to_string(), val.to_string()));
            }),
            _ if contexto.is_none() => {
                contexto = Some(x.clone());
                Ok(())
            }
            _ => Err(format!("argumento inesperado: {x}")),
        };
        if let Err(e) = r {
            eprintln!("[loader] {e}");
            return 2;
        }
    }
    let Some(contexto) = contexto else {
        eprintln!(
            "uso: loader build [-t nome] [-f Dockerfile] [-o saida.tar] [--build-arg K=V] [--target estagio] <contexto>"
        );
        return 2;
    };
    if nome.is_none() && saida.is_none() {
        eprintln!("[loader] build precisa de -t nome ou -o saida.tar");
        return 2;
    }
    let ctx = Path::new(&contexto);
    let df = arquivo.map_or_else(|| ctx.join("Dockerfile"), std::path::PathBuf::from);
    let feito = std::fs::read_to_string(&df)
        .map_err(|e| format!("{}: {e}", df.display()))
        .and_then(|texto| {
            dockerfile::constroi(
                &dockerfile::Pedido {
                    texto: &texto,
                    contexto: ctx,
                    args,
                    alvo,
                },
                nome.as_deref().map(loja::nome_completo).as_deref(),
            )
        })
        .and_then(|tar| {
            if let Some(n) = &nome {
                loja::guarda(n, &tar)?;
            }
            if let Some(s) = &saida {
                std::fs::write(s, &tar).map_err(|e| format!("{s}: {e}"))?;
            }
            Ok(())
        });
    match feito {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("[loader] {e}");
            1
        }
    }
}

/// `build <rootfs> <manifesto> -o <saida>`.
fn comando_build(a: &[String]) -> i32 {
    // Com dois argumentos soltos (rootfs e compose) vale a forma antiga; com um, é um Dockerfile.
    let soltos = {
        let mut n = 0;
        let mut it = a.iter();
        while let Some(x) = it.next() {
            if matches!(x.as_str(), "-t" | "-f" | "-o" | "--target" | "--build-arg") {
                it.next();
            } else {
                n += 1;
            }
        }
        n
    };
    if soltos != 2 {
        return comando_dockerfile(a);
    }
    let [rootfs, manifesto, o, saida] = a else {
        eprintln!("uso: loader build <rootfs> <compose.yml> -o <imagem>");
        return 2;
    };
    if o != "-o" {
        eprintln!("uso: loader build <rootfs> <compose.yml> -o <imagem>");
        return 2;
    }
    let feito = std::fs::read_to_string(manifesto)
        .map_err(|e| format!("{manifesto}: {e}"))
        .and_then(|texto| imagem::build(Path::new(rootfs), &texto, Path::new(saida)));
    match feito {
        Ok(n) => {
            eprintln!("[loader] imagem {saida}: {n} entradas");
            0
        }
        Err(e) => {
            eprintln!("[loader] {e}");
            1
        }
    }
}

/// `run`: no AppContainer o pai só prepara o isolamento e o filho recebe a imagem por memória;
/// nos demais modos a imagem é lida aqui mesmo. Só volta no processo que vai rodar o convidado.
fn prepara_imagem(
    a: &[String],
) -> Result<(imagem::Imagem, compose::Manifesto, Vec<String>), String> {
    // O filho do AppContainer: a imagem e o Compose vieram pelas seções herdadas.
    if let Some((e, bytes)) = sandbox::inicia_filho_ac()? {
        return imagem::prepara_de(&e, Some(bytes));
    }
    let e = imagem::Entrada::analisa(a)?;
    if sandbox::eh_filho() {
        return imagem::prepara_de(&e, None);
    }
    let compose = e.compose()?;
    if status::current_id().is_none() {
        let image = e
            .imagem
            .clone()
            .or_else(|| compose.as_ref().map(|c| c.imagem.clone()));
        status::register(image.as_deref().unwrap_or(""), "no");
    }
    // Os limites do manifesto valem pelo Job Object.
    // SAFETY: ainda só há uma thread, antes de qualquer trabalho do loader.
    unsafe {
        if let Some(b) = compose.as_ref().and_then(|c| c.memoria) {
            env::set_var(sandbox::VAR_MEMORIA, b.to_string());
        }
        if let Some(n) = compose.as_ref().and_then(|c| c.processos) {
            env::set_var(sandbox::VAR_PROCESSOS, n.to_string());
        }
        if let Some(c) = compose.as_ref() {
            env::set_var(sandbox::VAR_REDE, sandbox::nome_da_rede(c.rede));
        }
    }
    match sandbox::modo_da_imagem() {
        sandbox::Modo::AppContainer => match sandbox::executar_appcontainer(&e, compose.as_ref()) {
            Ok(codigo) => {
                status::unregister();
                exit(codigo as i32)
            }
            Err(m) => Err(m),
        },
        sandbox::Modo::Job => {
            // SAFETY: ainda só há uma thread.
            unsafe { env::set_var(sandbox::VAR_SANDBOX, "1") };
            imagem::prepara_de(&e, None)
        }
        sandbox::Modo::Nenhum => imagem::prepara_de(&e, None),
    }
}
