//! `loader compose`: a project of several services, like `docker compose`.
//!
//! Each service runs as its own `loader run` process (its own container). Their output goes to
//! `ELFO_HOME/logs/<project>/<service>.log`; the registry (`status`) says which ones are alive.
//! Services reach each other by name through the project network (`ports`).

use crate::compose::{self, Condition, Project};
use crate::containers;
use crate::status;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_ctrl_c(_: u32) -> i32 {
    INTERRUPTED.store(true, SeqCst);
    1
}

struct Options {
    file: String,
    project: Option<String>,
}

/// `loader compose [-f file] [-p name] <command> [args]`.
pub fn command(args: &[String]) -> i32 {
    let mut o = Options {
        file: String::new(),
        project: None,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-f" | "--file" => {
                let Some(v) = args.get(i + 1) else {
                    return usage();
                };
                o.file.clone_from(v);
                i += 2;
            }
            "-p" | "--project-name" => {
                let Some(v) = args.get(i + 1) else {
                    return usage();
                };
                o.project = Some(v.clone());
                i += 2;
            }
            _ => break,
        }
    }
    let Some(cmd) = args.get(i) else {
        return usage();
    };
    let rest = &args[i + 1..];
    if o.file.is_empty() {
        match [
            "compose.yaml",
            "compose.yml",
            "docker-compose.yml",
            "docker-compose.yaml",
        ]
        .iter()
        .find(|f| Path::new(f).is_file())
        {
            Some(f) => o.file = (*f).to_string(),
            None => {
                eprintln!("[loader] no compose file found (use -f)");
                return 1;
            }
        }
    }
    let result = match cmd.as_str() {
        "up" => up(&o, rest),
        "down" => down(&o, rest, true),
        "stop" => down(&o, rest, false),
        "restart" => restart(&o, rest),
        "ps" => ps(&o),
        "logs" => logs(&o, rest),
        "config" => config(&o),
        _ => return usage(),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("[loader] {e}");
            1
        }
    }
}

fn usage() -> i32 {
    eprintln!(
        "usage: loader compose [-f file] [-p name] up [-d] [service...] | down | stop [service...] | restart [service...] | ps | logs [-f] [--tail N] [service...] | config"
    );
    2
}

fn load(o: &Options) -> Result<(Project, PathBuf), String> {
    let (text, dir) = crate::image::read_compose(&o.file)?;
    let name = o.project.clone().unwrap_or_else(|| default_name(&o.file));
    Ok((compose::parse_project(&text, &name)?, dir))
}

/// Project name from the folder of the file: lowercase letters, digits, `-` and `_`.
fn default_name(file: &str) -> String {
    let abs = std::fs::canonicalize(file).unwrap_or_else(|_| PathBuf::from(file));
    let folder = abs.parent().and_then(|p| p.file_name()).map_or_else(
        || "elfo".to_string(),
        |n| n.to_string_lossy().to_lowercase(),
    );
    let name: String = folder
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        .collect();
    if name.is_empty() {
        "elfo".to_string()
    } else {
        name
    }
}

fn log_path(p: &Project, service: &str) -> PathBuf {
    containers::log_path(&record_name(p, service))
}

/// The wanted services and everything they depend on; all of them when none is named.
fn selection(p: &Project, wanted: &[String]) -> Result<BTreeSet<usize>, String> {
    let mut set = BTreeSet::new();
    let mut todo: Vec<usize> = Vec::new();
    if wanted.is_empty() {
        todo.extend(0..p.services.len());
    }
    for w in wanted {
        todo.push(
            p.services
                .iter()
                .position(|s| &s.name == w)
                .ok_or_else(|| format!("no such service: {w}"))?,
        );
    }
    while let Some(i) = todo.pop() {
        if set.insert(i) {
            for (d, _, _) in &p.services[i].manifest.depends_on {
                if let Some(j) = p.services.iter().position(|s| &s.name == d) {
                    todo.push(j);
                }
            }
        }
    }
    Ok(set)
}

/// The record of service `index` (created on the first `up`), started detached.
fn spawn(p: &Project, file: &str, index: usize, detach: bool) -> Result<Child, String> {
    let s = &p.services[index];
    let name = record_name(p, &s.name);
    if !containers::exists(&name) {
        let abs = std::fs::canonicalize(file).map_err(|e| format!("{file}: {e}"))?;
        let abs = abs.to_string_lossy().trim_start_matches(r"\?\").to_string();
        containers::create(&name, &abs, &s.name, &p.name, &s.manifest.image, false)?;
    }
    containers::start(&name, detach)
}

/// Waits for what service `index` depends on, as its conditions say.
fn wait_dependencies(
    p: &Project,
    index: usize,
    children: &mut [Option<Child>],
) -> Result<(), String> {
    for (dep, condition, required) in &p.services[index].manifest.depends_on {
        let Some(j) = p.services.iter().position(|s| &s.name == dep) else {
            continue;
        };
        let limit = Instant::now() + Duration::from_secs(600);
        loop {
            if INTERRUPTED.load(SeqCst) {
                return Err("interrupted".to_string());
            }
            let child = children.get_mut(j).and_then(Option::as_mut);
            let (exited, id) = match child {
                Some(c) => (c.try_wait().map_err(|e| e.to_string())?, Some(c.id())),
                // Started by an earlier `up`: only the registry knows it.
                None => (None, containers::running(&record_name(p, dep))),
            };
            if id.is_none() && exited.is_none() && !*required {
                break;
            }
            let ok = match (condition, id) {
                (Condition::Started, _) => id.is_some() || exited.is_some(),
                (Condition::Healthy, Some(id)) => {
                    if exited.is_some() {
                        return Err(format!("dependency {dep} failed to start"));
                    }
                    status::field(id, "health").as_deref() == Some("healthy")
                }
                (Condition::Completed, _) => match exited {
                    Some(code) if code.success() => true,
                    Some(_) => return Err(format!("dependency {dep} failed")),
                    None if id.is_none() => {
                        return Err(format!("dependency {dep} was not started"));
                    }
                    None => false,
                },
                (Condition::Healthy, None) => {
                    return Err(format!("dependency {dep} was not started"));
                }
            };
            if ok {
                break;
            }
            if Instant::now() > limit {
                return Err(format!("dependency {dep} did not become ready in time"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

fn up(o: &Options, args: &[String]) -> Result<i32, String> {
    let detach = args.iter().any(|a| a == "-d" || a == "--detach");
    let abort = args.iter().any(|a| a == "--abort-on-container-exit");
    let names: Vec<String> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .cloned()
        .collect();
    let (project, _) = load(o)?;
    let chosen = selection(&project, &names)?;
    // SAFETY: registering a console handler has no memory requirements.
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl_c), 1);
    }
    if detach {
        containers::not_inheritable();
    }
    let mut children: Vec<Option<Child>> = (0..project.services.len()).map(|_| None).collect();
    for index in compose::order(&project) {
        if !chosen.contains(&index) {
            continue;
        }
        let service = &project.services[index];
        if containers::running(&record_name(&project, &service.name)).is_some() {
            eprintln!("[loader] {} is already running", service.name);
            continue;
        }
        if let Err(e) = wait_dependencies(&project, index, &mut children) {
            stop_children(&mut children);
            return Err(format!("{}: {e}", service.name));
        }
        children[index] = Some(spawn(&project, &o.file, index, detach)?);
        eprintln!("[loader] {}: started", service.name);
    }
    if detach {
        // Give a service that fails right away the chance to say so.
        std::thread::sleep(Duration::from_millis(300));
        for (i, c) in children.iter_mut().enumerate() {
            if let Some(code) = c.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
                eprintln!("[loader] {} exited with {code}", project.services[i].name);
            }
        }
        return Ok(0);
    }
    follow(&project, &mut children, abort)
}

/// Name of the container record of a service: its `container_name`, or `<project>-<service>-1`.
fn record_name(p: &Project, service: &str) -> String {
    p.services
        .iter()
        .find(|s| s.name == service)
        .map(|s| s.manifest.container_name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("{}-{service}-1", p.name))
}

/// Foreground: prints the services' output until they all end (or Ctrl+C).
fn follow(p: &Project, children: &mut [Option<Child>], abort: bool) -> Result<i32, String> {
    let mut offsets = vec![0u64; p.services.len()];
    let mut code = 0;
    loop {
        for (i, s) in p.services.iter().enumerate() {
            if children[i].is_some() {
                print_new(p, &s.name, &mut offsets[i], width(p));
            }
        }
        let mut running = false;
        for (i, c) in children.iter_mut().enumerate() {
            let Some(child) = c else { continue };
            match child.try_wait().map_err(|e| e.to_string())? {
                None => running = true,
                Some(status) => {
                    print_new(p, &p.services[i].name, &mut offsets[i], width(p));
                    eprintln!("[loader] {} exited with {status}", p.services[i].name);
                    if abort {
                        INTERRUPTED.store(true, SeqCst);
                        code = status.code().unwrap_or(1);
                    }
                    *c = None;
                }
            }
        }
        if INTERRUPTED.load(SeqCst) {
            eprintln!("[loader] stopping...");
            stop_children(children);
            return Ok(code);
        }
        if !running {
            return Ok(code);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn width(p: &Project) -> usize {
    p.services.iter().map(|s| s.name.len()).max().unwrap_or(0)
}

/// Prints what was added to a service's log since `offset`, one prefixed line at a time.
fn print_new(p: &Project, service: &str, offset: &mut u64, width: usize) {
    let Ok(mut f) = File::open(log_path(p, service)) else {
        return;
    };
    if f.seek(SeekFrom::Start(*offset)).is_err() {
        return;
    }
    let mut data = Vec::new();
    if f.read_to_end(&mut data).is_err() {
        return;
    }
    // Only whole lines; the rest waits for the next round.
    let end = data.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    for line in String::from_utf8_lossy(&data[..end]).lines() {
        println!("{service:<width$} | {line}");
    }
    *offset += end as u64;
}

fn stop_children(children: &mut [Option<Child>]) {
    let ids: Vec<u32> = children.iter().flatten().map(Child::id).collect();
    stop_all(&ids);
    for c in children.iter_mut().flatten() {
        let _ = c.wait();
    }
}

/// Stops containers at the same time.
fn stop_all(ids: &[u32]) {
    std::thread::scope(|s| {
        for id in ids {
            s.spawn(|| status::stop_id(*id));
        }
    });
}

/// The running containers of a project (service name, pid).
fn members(project: &Project) -> Vec<(String, u32)> {
    project
        .services
        .iter()
        .filter_map(|s| {
            containers::running(&record_name(project, &s.name)).map(|id| (s.name.clone(), id))
        })
        .collect()
}

fn down(o: &Options, args: &[String], remove: bool) -> Result<i32, String> {
    let names: Vec<String> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .cloned()
        .collect();
    let (project, _) = load(o)?;
    let chosen: BTreeSet<String> = if names.is_empty() {
        project.services.iter().map(|s| s.name.clone()).collect()
    } else {
        selection(&project, &names)?
            .into_iter()
            .map(|i| project.services[i].name.clone())
            .filter(|n| names.contains(n))
            .collect()
    };
    let ids: Vec<u32> = members(&project)
        .into_iter()
        .filter(|(s, _)| chosen.contains(s))
        .map(|(_, id)| id)
        .collect();
    stop_all(&ids);
    for n in &chosen {
        eprintln!("[loader] {n}: stopped");
        if remove {
            containers::remove(&record_name(&project, n));
        }
    }
    Ok(0)
}

fn restart(o: &Options, args: &[String]) -> Result<i32, String> {
    down(o, args, false)?;
    let mut a = vec!["-d".to_string()];
    a.extend(args.iter().cloned());
    up(o, &a)
}

fn ps(o: &Options) -> Result<i32, String> {
    let (project, _) = load(o)?;
    println!("{:<28} {:<16} STATUS", "NAME", "SERVICE");
    for s in &project.services {
        let line = members(&project)
            .into_iter()
            .find(|(n, _)| n == &s.name)
            .map(|(_, id)| {
                let health =
                    status::field(id, "health").map_or(String::new(), |h| format!(" ({h})"));
                format!("running{health}")
            })
            .unwrap_or_else(|| "exited".to_string());
        println!(
            "{:<28} {:<16} {line}",
            record_name(&project, &s.name),
            s.name
        );
    }
    Ok(0)
}

fn logs(o: &Options, args: &[String]) -> Result<i32, String> {
    let follow = args.iter().any(|a| a == "-f" || a == "--follow");
    let mut tail: Option<usize> = None;
    let mut names = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-f" | "--follow" => {}
            "--tail" => tail = it.next().and_then(|n| n.parse().ok()),
            x if x.starts_with('-') => return Err(format!("logs: unknown option {x}")),
            _ => names.push(a.clone()),
        }
    }
    let (project, _) = load(o)?;
    let chosen = selection(&project, &names)?;
    let w = width(&project);
    let mut offsets = vec![0u64; project.services.len()];
    for &i in &chosen {
        let s = &project.services[i];
        if let Some(n) = tail
            && let Ok(text) = std::fs::read_to_string(log_path(&project, &s.name))
        {
            let lines: Vec<&str> = text.lines().collect();
            for l in &lines[lines.len().saturating_sub(n)..] {
                println!("{:<w$} | {l}", s.name);
            }
            offsets[i] = text.len() as u64;
        }
    }
    // SAFETY: registering a console handler has no memory requirements.
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl_c), 1);
    }
    loop {
        for &i in &chosen {
            print_new(&project, &project.services[i].name, &mut offsets[i], w);
        }
        if !follow || INTERRUPTED.load(SeqCst) {
            return Ok(0);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn config(o: &Options) -> Result<i32, String> {
    let (project, _) = load(o)?;
    println!("name: {}", project.name);
    println!("services:");
    for s in compose::order(&project)
        .into_iter()
        .map(|i| &project.services[i])
    {
        println!("  {}:", s.name);
        println!("    address: 127.77.0.{}", s.manifest.service_index);
        if !s.manifest.depends_on.is_empty() {
            let d: Vec<&str> = s
                .manifest
                .depends_on
                .iter()
                .map(|(n, _, _)| n.as_str())
                .collect();
            println!("    depends_on: [{}]", d.join(", "));
        }
    }
    Ok(0)
}
