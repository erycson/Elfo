//! Elfo: runs a static Linux x86-64 ELF inside Windows (user mode).
//! Usage: `elfo <program> [arguments...]`. Enable tracing with `LOADER_TRACE=1`.

mod acl;
mod afd;
#[cfg(test)]
mod alone;
mod alu;
mod api;
mod attach;
mod attest;
mod audio;
mod bell;
mod blkio;
mod breakpoints;
mod build_cache;
mod builder;
mod bulk;
mod caps;
mod cdi;
mod charge;
mod cli;
mod compose;
mod containers;
mod cpusets;
mod cred;
mod dockerfile;
mod elf;
mod elf_image;
mod endpoints;
mod engine;
mod exec;
mod files;
mod forward;
mod fsemu;
mod futex;
mod gpu;
mod gui;
mod health;
mod heap;
mod help;
mod hostfs;
mod hostinfo;
mod image;
mod images;
mod input;
mod iocount;
mod ipam;
mod ipcns;
mod job;
mod json;
mod layer;
mod limits;
mod loader;
mod logdriver;
mod maps;
mod mem;
mod mm;
mod neighbors;
mod netns;
mod nfs;
mod oci_hooks;
mod oom;
mod others;
mod peer;
mod pidns;
mod plugins;
mod ports;
mod process;
mod procfs;
mod procns;
mod procpeer;
mod procs;
mod progress;
mod project;
mod ptrace;
mod ram;
mod registry;
mod regs;
mod renames;
mod requests;
mod resolve;
mod resources;
mod rewrite;
mod room;
mod salvage;
mod sandbox;
mod scans;
mod section;
mod sha256;
mod shape;
mod signals;
mod simd;
mod sites;
mod smaps;
mod ssh_agent;
mod stack;
mod status;
mod store;
mod sys;
mod sysv;
mod tar;
mod template;
mod threads;
mod tls;
mod top;
mod trace;
mod tree;
mod tty;
mod veh;
mod vmaccess;
mod volume_driver;
mod yaml;

use std::env;
use std::path::Path;
use std::process::exit;
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
};

/// A fault of the loader ends the process at once. Otherwise Windows may keep it for its error
/// report, or show a window, while a container waits for its end. The children inherit it.
fn end_on_a_fault() {
    // SAFETY: only sets a mode of the process.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
}

fn main() {
    end_on_a_fault();
    salvage::take_env();
    cpusets::keep_windows_free();
    api::remember_environment();
    // Also in the process outside the sandbox, which opens files for the one inside and has the
    // OOM killer.
    if let Some(how) = env::var_os("LOADER_TRACE") {
        trace::enable(&how);
    }
    if env::args().nth(1).as_deref() == Some(audio::midi::HUB) {
        audio::midi::hub();
        return;
    }
    let mut args: Vec<String> = env::args().skip(1).collect();
    if !args.is_empty() {
        normalize(&mut args);
    }
    // A file with the name of a command is a program to run, with its own `--help`.
    if args.first().is_none_or(|a| !Path::new(a).is_file())
        && let Some((text, code)) = help::answer(&args)
    {
        if code == 0 {
            print!("{text}");
        } else {
            eprint!("{text}");
        }
        exit(code);
    }
    let program = &args[0];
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
    // The child in the sandbox cannot see the program it was given.
    if !help::is_command(program) && !sandbox::is_child() && !Path::new(program).exists() {
        eprint!("{}", help::unknown(program));
        exit(1);
    }
    // The sandboxed child gets the same arguments and cannot see the files they name: the parent
    // already did this.
    if program == "run"
        && !Path::new(program).is_file()
        && !sandbox::is_child()
        && engine::docker_style(&args[1..])
    {
        if engine::detach_requested(&args[1..]) {
            exit(engine::run_detached(&args[1..]));
        }
        if engine::runs_apart() {
            exit(engine::run_attached(&args[1..]));
        }
        match engine::run_foreground(&args[1..]) {
            Ok(a) => {
                sandbox::set_child_args(a.clone());
                args = a;
            }
            Err(e) => {
                engine::say(&e);
                exit(1);
            }
        }
    }
    // `compose` pulls for its services, and a supervised restart keeps the image it has.
    if args[0] == "run"
        && !Path::new(&args[0]).is_file()
        && !sandbox::is_child()
        && env::var_os(health::VAR_SUPERVISED).is_none()
        && env::var_os("ELFO_SERVICE").is_none()
        && env::var_os(attach::VAR_HELD).is_none()
        && let Err(e) = engine::fetch_for_file(&args[1..])
    {
        engine::say(&e);
        exit(1);
    }
    let program = &args[0].clone();
    if matches!(program.as_str(), "load" | "pull" | "images") && !Path::new(program).is_file() {
        exit(command_store(program, &args[1..]));
    }
    if program == "run"
        && !Path::new(program).is_file()
        && env::var_os(health::VAR_SUPERVISED).is_none()
        && let Ok(e) = image::Input::parse(&args[1..])
        && let Ok(Some(mut c)) = e.compose()
        && c.restart != health::Restart::Never
    {
        if let Err(m) = fix_ports(&e, &mut c) {
            engine::say(&m);
            exit(1);
        }
        let image = e.image.clone().unwrap_or_else(|| c.image.clone());
        status::register(&image, &format!("{:?}", c.restart));
        if let Some(id) = status::current_id() {
            status::record(id, &c);
        }
        let code = health::supervise(&args[1..], c.restart, c.pacing);
        status::finish(code);
        exit(code);
    }
    if program == "run"
        && !Path::new(program).is_file()
        && sandbox::is_held()
        && let Ok(e) = image::Input::parse(&args[1..])
        && let Ok(Some(c)) = e.compose()
    {
        exit(sandbox::hold(&c).unwrap_or_else(|e| {
            engine::say(&e);
            start_failed(&e)
        }));
    }
    let image = if program == "run" && !Path::new(program).is_file() {
        match prepare_image(&args[1..]) {
            Ok(i) => Some(i),
            Err(e) => {
                engine::say(&e);
                exit(start_failed(&e));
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
    if trace::enabled() {
        hostinfo::tell();
    }
    if sandbox::request() {
        match sandbox::run_child() {
            Ok(code) => {
                // The child is not the one the registry knows, so it leaves the end to this one.
                status::finish(process::guest_exit_code(code));
                exit(code as i32)
            }
            Err(e) => {
                engine::say(&e);
                exit(start_failed(&e));
            }
        }
    }
    process::die_on_panic();
    // `run` only returns on error (Ok carries Infallible), so the only case is Err.
    let Err(e) = match &image {
        Some((img, m, extra)) => loader::run_image(img, m, extra),
        None => loader::run(Path::new(program), &args),
    };
    tty::finish();
    engine::say(&e);
    exit(start_failed(&e));
}

/// A container that could not start: its record keeps why and, if no other process will write
/// it, how it ended. Returns the status to exit with, which in a container is Docker's.
fn start_failed(error: &str) -> i32 {
    let id = status::current_id();
    let name = id
        .and_then(|id| status::get(id, "name"))
        .or_else(|| env::var("ELFO_NAME").ok())
        // The sandbox does not reach the records.
        .filter(|n| sandbox::is_child() || containers::exists(n));
    let code = match containers::start_status(error) {
        125 if name.is_none() => 1,
        code => code,
    };
    if sandbox::is_child() {
        // The process outside writes the record.
        oci_hooks::record_error(error);
        return code;
    }
    let Some(name) = name else { return code };
    containers::set_start_error(&name, error);
    match id {
        Some(id) if id == std::process::id() => status::finish(code),
        // A restart policy's: the process above it ends the record.
        Some(_) => {}
        None => {
            containers::failed_start(&name, code);
            let remove = containers::spec(&name).get("rm").is_some_and(|r| r == "1");
            if remove && env::var_os(containers::VAR_AWAITED).is_none() {
                containers::remove(&name);
            }
        }
    }
    code
}

/// `docker load < image.tar`: the archive arrives on the input.
fn load_stdin(name: Option<&str>) -> Result<Vec<String>, String> {
    use std::io::IsTerminal;
    let mut input = std::io::stdin().lock();
    if input.is_terminal() {
        return Err("requested load from stdin, but stdin is empty".into());
    }
    let dir = store::home().join("tmp");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!("load-{}.tar", std::process::id()));
    let result = std::fs::File::create(&file)
        .and_then(|mut f| std::io::copy(&mut input, &mut f))
        .map_err(|e| e.to_string())
        .and_then(|_| store::load(&file, name));
    let _ = std::fs::remove_file(&file);
    result
}

/// `load <tar> [-t name]`, `pull <name>` e `images`.
/// The container commands (`docker ps`, `docker stop`, ...). `None`: not one of them.
/// `docker image ls`, `container rm`, `buildx build`...: the same commands under their short names.
fn normalize(args: &mut Vec<String>) {
    if Path::new(&args[0]).is_file() || args.len() < 2 {
        return;
    }
    let sub = args[1].as_str();
    let mapped = match (args[0].as_str(), sub) {
        // `image --help`: the help of `image`, not a command of that name.
        (_, s) if s.starts_with('-') => return,
        ("image", "ls" | "list") => "images",
        ("image", "remove" | "rm") => "rmi",
        ("image", "inspect") => "image-inspect",
        ("image", "prune") => "image-prune",
        ("image", s) if !matches!(s, "images") => s,
        ("container", "ls" | "list") => "ps",
        ("container", "remove") => "rm",
        ("container", s) => s,
        ("buildx" | "builder", "build") => "build",
        ("builder" | "buildx", "prune") => "builder-prune",
        _ => return,
    }
    .to_string();
    args.remove(0);
    args[0] = mapped;
}

/// Image events (`tag`, `delete`, `save`, `import`, `push`) after a command that went well.
fn image_event(action: &str, a: &[String], f: fn(&[String]) -> i32) -> i32 {
    let code = f(a);
    if code == 0
        && let Some(n) = a.iter().find(|x| !x.starts_with('-'))
    {
        resources::emit("image", action, n, &[("name", n.as_str())]);
    }
    code
}

fn engine_command(program: &str, a: &[String]) -> Option<i32> {
    Some(match program {
        "exec" => {
            let c = engine::container_in(a);

            let code = engine::exec(a);
            engine::announce(c.as_deref(), "exec_create");
            engine::announce(c.as_deref(), "exec_start");
            engine::announce_with(c.as_deref(), "exec_die", &[("exitCode", &code.to_string())]);
            code
        }
        "attach" => engine::attach(a),
        "diff" => engine::diff(a),
        "export" => engine::with_event("export", a, engine::export),
        "cp" => engine::with_event("copy", a, engine::cp),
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
        "top" => engine::with_event("top", a, engine::top),
        "stats" => engine::stats(a),
        "port" => engine::port(a),
        "rename" => engine::rename(a),
        "update" => engine::update(a),
        "events" => resources::events(a),
        "volume" => resources::volume(a),
        "network" => resources::network(a),
        "system" => resources::system(a),
        "version" => resources::version(a),
        "info" => resources::info(a),
        "prune" => engine::prune(a),
        "images" => images::images(a),
        "tag" => image_event("tag", a, images::tag),
        "rmi" => image_event("delete", a, images::rmi),
        "save" => image_event("save", a, images::save),
        "import" => image_event("import", a, images::import),
        "history" => images::history(a),
        "commit" => engine::with_event("commit", a, images::commit),
        "login" => images::login(a),
        "logout" => images::logout(a),
        "push" => image_event("push", a, images::push),
        "search" => images::search(a),
        "image-inspect" => images::inspect(a),
        "image-prune" => images::prune(a),
        "builder-prune" => resources::builder_prune(a),
        "api" => api::main(a),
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
            match file.filter(|f| f != "-") {
                Some(f) => store::load(Path::new(&f), name.as_deref()),
                None => load_stdin(name.as_deref()),
            }
        }
        "pull" => match ops.as_slice() {
            [name] => registry::pull(
                name,
                if quiet {
                    registry::Show::Quiet
                } else {
                    registry::Show::All
                },
            )
            .map(|n| vec![n]),
            _ => Err("usage: pull [OPTIONS] NAME[:TAG|@DIGEST]".to_string()),
        },
        _ => Err("usage: elfo load <tar> | pull <name> | images".to_string()),
    };
    match r {
        Ok(names) => {
            for n in &names {
                let action = if cmd == "load" { "load" } else { "pull" };
                resources::emit("image", action, n, &[("name", n.as_str())]);
            }
            if !quiet {
                names.iter().for_each(|n| {
                    if cmd == "load" {
                        if store::is_untagged(n) {
                            println!("Loaded image ID: {n}");
                        } else {
                            println!("Loaded image: {n}");
                        }
                    }
                });
            }
            0
        }
        Err(e) => {
            engine::say(&e);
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
            if builder::VALUE_FLAGS.contains(&x.as_str()) {
                it.next();
            } else if !x.starts_with('-') || x == "-" {
                n += 1;
            }
        }
        n
    };
    if loose != 2 {
        return builder::command(a);
    }
    let [rootfs, manifest, o, output] = a else {
        eprintln!("usage: elfo build <rootfs> <compose.yml> -o <image>");
        return 2;
    };
    if o != "-o" {
        eprintln!("usage: elfo build <rootfs> <compose.yml> -o <image>");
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
            engine::say(&e);
            1
        }
    }
}

/// Chooses the host ports that were left open (`ports: ["80"]`, `-P`) once, in the first
/// process of the container; the processes it starts get the same ones.
fn fix_ports(e: &image::Input, c: &mut compose::Manifest) -> Result<(), String> {
    if let Ok(v) = env::var(ports::VAR_PORTS) {
        c.ports = ports::from_field(&v);
        return Ok(());
    }
    if !c.publish_all && c.ports.iter().all(|p| p.host != 0) {
        return Ok(());
    }
    let mut exposed = c.expose.clone();
    if c.publish_all {
        exposed.extend(image::config_at(&e.path_image(Some(c))?)?.exposed);
    }
    ports::assign(&mut c.ports, &exposed, c.publish_all)?;
    let list: Vec<String> = c.ports.iter().map(ports::Port::field).collect();
    // SAFETY: there is still only one thread, before any loader work.
    unsafe { env::set_var(ports::VAR_PORTS, list.join(",")) };
    Ok(())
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
    let mut compose = e.compose()?;
    // SAFETY: there is still only one thread, before any loader work.
    unsafe { cdi::hand_over() };
    if let Some(c) = compose.as_mut() {
        fix_ports(&e, c)?;
    }
    containers::prepare_log(compose.as_ref());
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
    let short_id = status::current_id()
        .and_then(|id| status::get(id, "name"))
        .and_then(|n| containers::read(&n).remove("id"));
    if let (Some(short), Some(id)) = (&short_id, status::current_id())
        && status::get(id, "hostname").is_none()
    {
        status::set(id, "hostname", short);
    }
    if let Some(c) = compose.as_ref() {
        pidns::prepare(c.limits.get("pid").unwrap_or(""))?;
        ipcns::prepare(c.limits.get("ipc").unwrap_or(""))?;
        volume_driver::agrees_on_memory(c)?;
        ipcns::prepare_network(
            c.network == compose::Network::Host,
            &c.share_network,
            &c.project,
        );
        // What a container that had this number listened on is gone. Not on a restart of the
        // policy, and not for one that joins: the namespace is the other's.
        if c.share_network.is_empty() && env::var_os(health::VAR_SUPERVISED).is_none() {
            ports::forget(&ports::project_key(&c.project), c.service_index);
        }
    }
    let netns_owner = status::current_id()
        .and_then(|id| status::get(id, "name").map(|n| (id, n)))
        .and_then(|(id, name)| {
            let owner = netns::owner(&name);
            // The host's network stays when the container that was joined goes.
            let host = compose
                .as_ref()
                .is_some_and(|c| c.network == compose::Network::Host);
            if owner != name && !host {
                let run = netns::run_of(&owner).unwrap_or_default();
                status::set(id, netns::RUN_FIELD, &run);
            }
            containers::read(&owner).remove("id")
        });
    // The manifest limits apply through the Job Object.
    let network_rules = status::current_id()
        .and_then(|id| status::get(id, "name"))
        .map(|n| resources::network_rules(&netns::owner(&n)).field());
    // SAFETY: there is still only one thread, before any loader work.
    unsafe {
        match network_rules {
            Some(rules) => env::set_var(loader::VAR_NETWORK_RULES, rules),
            None => env::remove_var(loader::VAR_NETWORK_RULES),
        }
        match netns_owner {
            Some(id) => env::set_var(loader::VAR_NETNS_OWNER, id),
            None => env::remove_var(loader::VAR_NETNS_OWNER),
        }
        match short_id {
            Some(short) => env::set_var(loader::VAR_HOSTNAME, short),
            None => env::remove_var(loader::VAR_HOSTNAME),
        }
        if let Some(c) = compose.as_ref()
            && let Some(b) = sandbox::memory_of(c.memory, c.limits.num("memswap"))
        {
            env::set_var(sandbox::VAR_MEMORY, b.to_string());
        }
        match compose.as_ref() {
            Some(c) => env::set_var(sandbox::VAR_CGROUP, limits::encode(&c.limits.kv)),
            None => env::remove_var(sandbox::VAR_CGROUP),
        }
        if let Some(n) = compose.as_ref().and_then(|c| c.processes) {
            env::set_var(sandbox::VAR_PROCESSES, n.to_string());
        }
        if let Some(c) = compose.as_ref() {
            for (var, v) in [
                (sandbox::VAR_CPU_RATE, c.cpu_rate.map(u64::from)),
                (sandbox::VAR_CPU_WEIGHT, c.cpu_weight.map(u64::from)),
                (sandbox::VAR_CPUSET, c.cpuset),
            ] {
                if let Some(v) = v {
                    env::set_var(var, v.to_string());
                }
            }
        }
        // Never what the caller's environment happens to have.
        match compose.as_ref().and_then(|c| c.limits.get("isolation")) {
            Some("compat") => env::set_var(sandbox::VAR_ISOLATION, "compat"),
            _ => env::remove_var(sandbox::VAR_ISOLATION),
        }
        if let Some(c) = compose.as_ref() {
            env::set_var(sandbox::VAR_NETWORK, sandbox::network_name(c.network));
            if c.tty {
                env::set_var("ELFO_TTY", "1");
                let input = if c.stdin_open { "1" } else { "0" };
                env::set_var(tty::VAR_INPUT, input);
            }
        }
    }
    if let Some(c) = compose.as_ref() {
        let id = status::current_id()
            .and_then(|id| status::get(id, "name"))
            .and_then(|n| containers::read(&n).remove("id"));
        // SAFETY: there is still only one thread, before any loader work.
        unsafe { oci_hooks::prepare_host(c, &id.unwrap_or_default()) };
    }
    let mode = sandbox::image_mode();
    if !matches!(mode, sandbox::Mode::AppContainer)
        && compose.as_ref().is_some_and(|c| c.api_socket.is_some())
    {
        let socket = env::temp_dir()
            .join("elfo-unix")
            .join(format!("api{}", std::process::id()));
        if let Err(e) = api::serve_guest(&socket) {
            engine::say(&e);
            exit(1);
        }
        // SAFETY: the server thread only reads the environment saved at start.
        unsafe { env::set_var(api::VAR_SOCKET, &socket) };
    }
    if !matches!(mode, sandbox::Mode::AppContainer)
        && let Err(e) = forward::serve()
    {
        engine::say(&e);
        exit(1);
    }
    match mode {
        sandbox::Mode::AppContainer => match sandbox::run_appcontainer(&e, compose.as_ref()) {
            Ok(code) => {
                // A signal death (OOM kill, crash) is 128 + signal, as Docker shows it.
                let code = process::guest_exit_code(code);
                status::finish(code);
                exit(code)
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
