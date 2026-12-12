//! loader: executa um ELF x86-64 estático do Linux dentro do Windows (modo usuário).
//! Uso: `loader <program> [argumentos...]`. Ativa o trace com `LOADER_TRACE=1`.

mod alu;
mod compose;
mod cred;
mod dockerfile;
mod elf;
mod elf_image;
mod exec;
mod files;
mod fsemu;
mod futex;
mod health;
mod hostfs;
mod image;
mod json;
mod loader;
mod mem;
mod mm;
mod neighbors;
mod ports;
mod process;
mod procfs;
mod ram;
mod registry;
mod regs;
mod rewrite;
mod sandbox;
mod section;
mod sha256;
mod signals;
mod sites;
mod stack;
mod status;
mod store;
mod sys;
mod sysv;
mod tar;
mod threads;
mod trace;
mod tree;
mod veh;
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
        exit(command_build(&args[1..]));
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
        exit(command_store(program, &args[1..]));
    }
    if program == "run"
        && !Path::new(program).is_file()
        && env::var_os(health::VAR_SUPERVISED).is_none()
        && let Ok(e) = image::Input::parse(&args[1..])
        && let Ok(Some(c)) = e.compose()
        && c.restart != health::Restart::Never
    {
        let image = e.image.clone().unwrap_or_else(|| c.image.clone());
        status::register(&image, &format!("{:?}", c.restart));
        let code = health::supervise(&args[1..], c.restart);
        status::unregister();
        exit(code);
    }
    let image = if program == "run" && !Path::new(program).is_file() {
        match prepare_image(&args[1..]) {
            Ok(i) => Some(i),
            Err(e) => {
                eprintln!("[loader] {e}");
                exit(1);
            }
        }
    } else {
        None
    };
    if let Some((_, m, _)) = image.as_ref() {
        for a in &m.warnings {
            eprintln!("[loader] aviso: {a}");
        }
    }
    if sandbox::request() {
        match sandbox::run_child() {
            Ok(code) => exit(code as i32),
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
    let Err(e) = match &image {
        Some((img, m, extra)) => loader::run_image(img, m, extra),
        None => loader::run(Path::new(program), &args),
    };
    eprintln!("[loader] {e}");
    exit(1);
}

/// `load <tar> [-t name]`, `pull <name>` e `images`.
fn command_store(cmd: &str, a: &[String]) -> i32 {
    let r = match (cmd, a) {
        ("load", [tar]) => store::load(Path::new(tar), None),
        ("load", [tar, t, name]) if t == "-t" => store::load(Path::new(tar), Some(name)),
        ("pull", [name]) => registry::pull(name).map(|n| vec![n]),
        ("images", []) => store::list().map(|v| {
            v.iter().for_each(|n| println!("{n}"));
            Vec::new()
        }),
        _ => {
            eprintln!("uso: loader load <tar> [-t nome] | pull <nome> | images");
            return 2;
        }
    };
    match r {
        Ok(names) => {
            names.iter().for_each(|n| eprintln!("[loader] imagem {n}"));
            0
        }
        Err(e) => {
            eprintln!("[loader] {e}");
            1
        }
    }
}

/// `build -t name [-f Dockerfile] [-o output] [--build-arg K=V] [--target estagio] <context>`.
fn command_dockerfile(a: &[String]) -> i32 {
    let (mut name, mut file, mut output, mut target) = (None, None, None, None);
    let mut args = Vec::new();
    let mut context = None;
    let mut it = a.iter();
    while let Some(x) = it.next() {
        let mut value = |n: &str| it.next().cloned().ok_or(format!("{n} precisa de um valor"));
        let r = match x.as_str() {
            "-t" => value("-t").map(|v| name = Some(v)),
            "-f" => value("-f").map(|v| file = Some(v)),
            "-o" => value("-o").map(|v| output = Some(v)),
            "--target" => value("--target").map(|v| target = Some(v)),
            "--build-arg" => value("--build-arg").map(|v| {
                let (k, val) = v.split_once('=').unwrap_or((&v, ""));
                args.push((k.to_string(), val.to_string()));
            }),
            _ if context.is_none() => {
                context = Some(x.clone());
                Ok(())
            }
            _ => Err(format!("argumento inesperado: {x}")),
        };
        if let Err(e) = r {
            eprintln!("[loader] {e}");
            return 2;
        }
    }
    let Some(context) = context else {
        eprintln!(
            "uso: loader build [-t nome] [-f Dockerfile] [-o saida.tar] [--build-arg K=V] [--target estagio] <contexto>"
        );
        return 2;
    };
    if name.is_none() && output.is_none() {
        eprintln!("[loader] build precisa de -t nome ou -o saida.tar");
        return 2;
    }
    let ctx = Path::new(&context);
    let df = file.map_or_else(|| ctx.join("Dockerfile"), std::path::PathBuf::from);
    let done = std::fs::read_to_string(&df)
        .map_err(|e| format!("{}: {e}", df.display()))
        .and_then(|text| {
            dockerfile::build(
                &dockerfile::Request {
                    text: &text,
                    context: ctx,
                    args,
                    target,
                },
                name.as_deref().map(store::name_full).as_deref(),
            )
        })
        .and_then(|tar| {
            if let Some(n) = &name {
                store::keep(n, &tar)?;
            }
            if let Some(s) = &output {
                std::fs::write(s, &tar).map_err(|e| format!("{s}: {e}"))?;
            }
            Ok(())
        });
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("[loader] {e}");
            1
        }
    }
}

/// `build <rootfs> <manifest> -o <output>`.
fn command_build(a: &[String]) -> i32 {
    // Com dois argumentos soltos (rootfs e compose) vale a forma antiga; com um, é um Dockerfile.
    let loose = {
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
    if loose != 2 {
        return command_dockerfile(a);
    }
    let [rootfs, manifest, o, output] = a else {
        eprintln!("uso: loader build <rootfs> <compose.yml> -o <imagem>");
        return 2;
    };
    if o != "-o" {
        eprintln!("uso: loader build <rootfs> <compose.yml> -o <imagem>");
        return 2;
    }
    let done = std::fs::read_to_string(manifest)
        .map_err(|e| format!("{manifest}: {e}"))
        .and_then(|text| image::build(Path::new(rootfs), &text, Path::new(output)));
    match done {
        Ok(n) => {
            eprintln!("[loader] imagem {output}: {n} entradas");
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
fn prepare_image(a: &[String]) -> Result<(image::Image, compose::Manifest, Vec<String>), String> {
    // O filho do AppContainer: a imagem e o Compose vieram pelas seções herdadas.
    if let Some((e, bytes)) = sandbox::start_child_ac()? {
        return image::prepare_of(&e, Some(bytes));
    }
    let e = image::Input::parse(a)?;
    if sandbox::is_child() {
        return image::prepare_of(&e, None);
    }
    let compose = e.compose()?;
    if status::current_id().is_none() {
        let image = e
            .image
            .clone()
            .or_else(|| compose.as_ref().map(|c| c.image.clone()));
        status::register(image.as_deref().unwrap_or(""), "no");
    }
    // Os limites do manifesto valem pelo Job Object.
    // SAFETY: ainda só há uma thread, antes de qualquer trabalho do loader.
    unsafe {
        if let Some(b) = compose.as_ref().and_then(|c| c.memory) {
            env::set_var(sandbox::VAR_MEMORY, b.to_string());
        }
        if let Some(n) = compose.as_ref().and_then(|c| c.processes) {
            env::set_var(sandbox::VAR_PROCESSES, n.to_string());
        }
        if let Some(c) = compose.as_ref() {
            env::set_var(sandbox::VAR_NETWORK, sandbox::network_name(c.network));
        }
    }
    match sandbox::image_mode() {
        sandbox::Mode::AppContainer => match sandbox::run_appcontainer(&e, compose.as_ref()) {
            Ok(code) => {
                status::unregister();
                exit(code as i32)
            }
            Err(m) => Err(m),
        },
        sandbox::Mode::Job => {
            // SAFETY: ainda só há uma thread.
            unsafe { env::set_var(sandbox::VAR_SANDBOX, "1") };
            image::prepare_of(&e, None)
        }
        sandbox::Mode::Disabled => image::prepare_of(&e, None),
    }
}
