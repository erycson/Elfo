//! loader: runs a static Linux x86-64 ELF inside Windows (user mode).
//! Usage: `loader <program> [arguments...]`. Enable tracing with `LOADER_TRACE=1`.

mod alu;
mod cli;
mod compose;
mod containers;
mod cred;
mod dockerfile;
mod elf;
mod elf_image;
mod engine;
mod exec;
mod files;
mod fsemu;
mod futex;
mod health;
mod hostfs;
mod image;
mod images;
mod json;
mod loader;
mod mem;
mod mm;
mod neighbors;
mod ports;
mod process;
mod procfs;
mod procs;
mod project;
mod ram;
mod registry;
mod regs;
mod requests;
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
mod template;
mod threads;
mod trace;
mod tree;
mod veh;
mod yaml;

use std::env;
use std::path::Path;
use std::process::exit;

fn main() {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let Some(program) = args.first() else {
        eprintln!(
            "usage: loader <program> [args...] | build <rootfs> <compose.yml> -o <image> | run <image> [-f compose.yml] [args...]"
        );
        exit(2);
    };
    // `build` and `run` are subcommands only when the first argument is not a file.
    if program == "build" && !Path::new(program).is_file() {
        exit(command_build(&args[1..]));
    }
    if program == "compose" && !Path::new(program).is_file() {
        exit(project::command(&args[1..]));
    }
    let program = &args[0].clone();
    if !Path::new(program).is_file()
        && let Some(code) = engine_command(program, &args[1..])
    {
        exit(code);
    }
    if program == "run" && !Path::new(program).is_file() && engine::docker_style(&args[1..]) {
        if engine::detach_requested(&args[1..]) {
            exit(engine::run_detached(&args[1..]));
        }
        match engine::run_foreground(&args[1..]) {
            Ok(a) => {
                sandbox::set_child_args(a.clone());
                args = a;
            }
            Err(e) => {
                eprintln!("[loader] {e}");
                exit(1);
            }
        }
    }
    let program = &args[0].clone();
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
        if let Some(id) = status::current_id() {
            status::record(id, &c);
        }
        let code = health::supervise(&args[1..], c.restart);
        status::finish(code);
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
            eprintln!("[loader] warning: {a}");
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
    // `run` only returns on error (Ok carries Infallible), so the only case is Err.
    let Err(e) = match &image {
        Some((img, m, extra)) => loader::run_image(img, m, extra),
        None => loader::run(Path::new(program), &args),
    };
    eprintln!("[loader] {e}");
    exit(1);
}

/// `load <tar> [-t name]`, `pull <name>` e `images`.
/// The container commands (`docker ps`, `docker stop`, ...). `None`: not one of them.
fn engine_command(program: &str, a: &[String]) -> Option<i32> {
    let (program, a): (&str, &[String]) = match (program, a.first()) {
        ("image", Some(sub)) => (
            match sub.as_str() {
                "ls" | "list" => "images",
                "remove" | "rm" => "rmi",
                "inspect" => "image-inspect",
                "prune" => "image-prune",
                s => s,
            },
            &a[1..],
        ),
        ("container", Some(sub)) => (
            match sub.as_str() {
                "ls" | "list" => "ps",
                "remove" => "rm",
                s => s,
            },
            &a[1..],
        ),
        (p, _) => (p, a),
    };
    Some(match program {
        "exec" => engine::exec(a),
        "attach" => engine::attach(a),
        "diff" => engine::diff(a),
        "export" => engine::export(a),
        "cp" => engine::cp(a),
        "create" => engine::create(a),
        "start" => engine::start(a),
        "stop" => engine::stop(a),
        "restart" => engine::restart(a),
        "kill" => engine::kill(a),
        "rm" => engine::rm(a),
        "ps" => engine::ps(a),
        "inspect" => engine::inspect(a),
        "logs" => engine::logs(a),
        "wait" => engine::wait(a),
        "pause" => engine::pause(a, true),
        "unpause" => engine::pause(a, false),
        "top" => engine::top(a),
        "stats" => engine::stats(a),
        "port" => engine::port(a),
        "rename" => engine::rename(a),
        "update" => engine::update(a),
        "events" => engine::events(a),
        "prune" => engine::prune(),
        "images" => images::images(a),
        "tag" => images::tag(a),
        "rmi" => images::rmi(a),
        "save" => images::save(a),
        "import" => images::import(a),
        "history" => images::history(a),
        "commit" => images::commit(a),
        "login" => images::login(a),
        "logout" => images::logout(a),
        "push" => images::push(a),
        "search" => images::search(a),
        "image-inspect" => images::inspect(a),
        "image-prune" => images::prune(a),
        _ => return None,
    })
}

fn command_store(cmd: &str, a: &[String]) -> i32 {
    let (flags, ops) = engine::split_flags(a, &["-i", "--input", "-t", "--platform"]);
    let quiet = engine::has(&flags, &["-q", "--quiet"]);
    let r = match cmd {
        "load" => {
            let file = engine::val(&flags, &["-i", "--input"])
                .map(str::to_string)
                .or_else(|| ops.first().cloned());
            let name = engine::val(&flags, &["-t"]).map(str::to_string);
            match file {
                Some(f) => store::load(Path::new(&f), name.as_deref()),
                None => Err("usage: load [-i file] [-q]".to_string()),
            }
        }
        "pull" => match ops.as_slice() {
            [name] => registry::pull(name).map(|n| vec![n]),
            _ => Err("usage: pull [OPTIONS] NAME[:TAG|@DIGEST]".to_string()),
        },
        _ => Err("usage: loader load <tar> | pull <name> | images".to_string()),
    };
    match r {
        Ok(names) => {
            if !quiet {
                names.iter().for_each(|n| {
                    if cmd == "load" {
                        println!("Loaded image: {n}");
                    } else {
                        println!("{n}");
                    }
                });
            }
            0
        }
        Err(e) => {
            eprintln!("[loader] {e}");
            1
        }
    }
}

/// `build -t name [-f Dockerfile] [-o output] [--build-arg K=V] [--target stage] <context>`.
fn command_dockerfile(a: &[String]) -> i32 {
    let (mut name, mut file, mut output, mut target) = (None, None, None, None);
    let mut args = Vec::new();
    let mut context = None;
    let mut it = a.iter();
    while let Some(x) = it.next() {
        let mut value = |n: &str| it.next().cloned().ok_or(format!("{n} needs a value"));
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
            _ => Err(format!("unexpected argument: {x}")),
        };
        if let Err(e) = r {
            eprintln!("[loader] {e}");
            return 2;
        }
    }
    let Some(context) = context else {
        eprintln!(
            "usage: loader build [-t name] [-f Dockerfile] [-o output.tar] [--build-arg K=V] [--target stage] <context>"
        );
        return 2;
    };
    if name.is_none() && output.is_none() {
        eprintln!("[loader] build needs -t name or -o output.tar");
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
    // With two loose arguments (rootfs and compose) the old form applies; with one, it is a Dockerfile.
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
        eprintln!("usage: loader build <rootfs> <compose.yml> -o <image>");
        return 2;
    };
    if o != "-o" {
        eprintln!("usage: loader build <rootfs> <compose.yml> -o <image>");
        return 2;
    }
    let done = std::fs::read_to_string(manifest)
        .map_err(|e| format!("{manifest}: {e}"))
        .and_then(|text| image::build(Path::new(rootfs), &text, Path::new(output)));
    match done {
        Ok(n) => {
            eprintln!("[loader] image {output}: {n} entries");
            0
        }
        Err(e) => {
            eprintln!("[loader] {e}");
            1
        }
    }
}

/// `run`: in the AppContainer the parent only prepares isolation and the child receives the image through memory;
/// in the other modes the image is read right here. Only returns in the process that will run the guest.
fn prepare_image(a: &[String]) -> Result<(image::Image, compose::Manifest, Vec<String>), String> {
    // The AppContainer child: the image and the Compose file came through the inherited sections.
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
        if let (Some(c), Some(id)) = (compose.as_ref(), status::current_id()) {
            status::record(id, c);
        }
    }
    // The manifest limits apply through the Job Object.
    // SAFETY: there is still only one thread, before any loader work.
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
                status::finish(code as i32);
                exit(code as i32)
            }
            Err(m) => Err(m),
        },
        sandbox::Mode::Job => {
            // SAFETY: there is still only one thread.
            unsafe { env::set_var(sandbox::VAR_SANDBOX, "1") };
            image::prepare_of(&e, None)
        }
        sandbox::Mode::Disabled => image::prepare_of(&e, None),
    }
}
