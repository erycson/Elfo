//! `elfo compose`: a project of several services, like `docker compose`.
//!
//! The model comes from `resolve` (files, `.env`, merge, profiles...). Each service becomes one or
//! more containers (`<project>-<service>-<n>`), each with a record of its own, a one-service
//! Compose file, the project's networks (`<project>_<name>`) and the labels `com.docker.compose.*`.
//! Everything that is not about the project as a whole (`exec`, `kill`, `top`...) is the
//! container command, run on the containers of the chosen services.

use crate::containers as c;
use crate::engine::{self, fail, has, split_flags, unknown, val};
use crate::resolve::{self, Options, Resolved, get, normalized, set, text};
use crate::resources;
use crate::status;
use crate::yaml::Value;
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicU8, Ordering::SeqCst};
use std::time::{Duration, Instant};

/// `--ansi`: 0 auto, 1 never, 2 always.
static ANSI: AtomicU8 = AtomicU8::new(0);
/// `--compatibility`: container names use `_` as v1 did.
static COMPAT: AtomicU8 = AtomicU8::new(0);
/// The prefix colours of Compose, in the order it hands them out.
const COLORS: [u8; 6] = [36, 33, 32, 35, 34, 31];

fn colored() -> bool {
    match ANSI.load(SeqCst) {
        1 => false,
        2 => true,
        _ => crate::tty::stdout_is_console(),
    }
}

fn separator() -> char {
    if COMPAT.load(SeqCst) == 1 { '_' } else { '-' }
}

type Map = Vec<(String, Value)>;

const LABEL_PROJECT: &str = "com.docker.compose.project";
const LABEL_SERVICE: &str = "com.docker.compose.service";
const LABEL_NUMBER: &str = "com.docker.compose.container-number";
const LABEL_HASH: &str = "com.docker.compose.config-hash";
const LABEL_ONEOFF: &str = "com.docker.compose.oneoff";
const LABEL_WORKDIR: &str = "com.docker.compose.project.working_dir";
const LABEL_FILES: &str = "com.docker.compose.project.config_files";
const LABEL_VERSION: &str = "com.docker.compose.version";
const LABEL_DEPENDS: &str = "com.docker.compose.depends_on";

#[derive(Default, Clone)]
struct Global {
    opts: Options,
    dry: bool,
    scale: Vec<(String, u32)>,
    quiet: bool,
    /// `--all-resources`: networks and volumes nobody uses are also handled.
    all: bool,
    /// `--parallel`: how many pulls at a time (`None` or -1: no limit).
    parallel: Option<i64>,
}

struct Ctx {
    r: Resolved,
    g: Global,
    /// Variables providers and models set on a service's containers.
    injected: std::sync::Mutex<BTreeMap<String, Vec<(String, String)>>>,
}

impl Ctx {
    /// The same project with other scale values and with the dry run off (for what a watcher does).
    fn with_scale(&self, scale: Vec<(String, u32)>) -> Ctx {
        Ctx {
            r: self.r.clone(),
            injected: std::sync::Mutex::new(self.injected.lock().expect("variables").clone()),
            g: Global {
                scale,
                ..self.g.clone()
            },
        }
    }
}

// ───────────────────────────── command line ─────────────────────────────

const GLOBAL_VALUES: &[&str] = &[
    "-f",
    "--file",
    "-p",
    "--project-name",
    "--env-file",
    "--profile",
    "--project-directory",
    "--ansi",
    "--progress",
    "--parallel",
];

/// `elfo compose [global options] <command> [args]`.
pub fn command(args: &[String]) -> i32 {
    let mut g = Global::default();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if !a.starts_with('-') || a == "-" {
            break;
        }
        let (k, inline) = match a.split_once('=') {
            Some((k, v)) if a.starts_with("--") => (k.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        i += 1;
        if GLOBAL_VALUES.contains(&k.as_str()) {
            let v = match inline {
                Some(v) => v,
                None => {
                    i += 1;
                    match args.get(i - 1) {
                        Some(v) => v.clone(),
                        None => return fail(format!("flag needs an argument: {k}")),
                    }
                }
            };
            match k.as_str() {
                "-f" | "--file" => g.opts.files.push(v),
                "-p" | "--project-name" => g.opts.project_name = Some(v),
                "--env-file" => g.opts.env_files.push(v),
                "--profile" => g.opts.profiles.push(v),
                "--project-directory" => g.opts.project_dir = Some(v),
                "--ansi" => match v.as_str() {
                    "never" => ANSI.store(1, SeqCst),
                    "always" => ANSI.store(2, SeqCst),
                    "auto" => ANSI.store(0, SeqCst),
                    _ => return fail(format!("invalid value for --ansi: {v}")),
                },
                "--progress" => {
                    if !matches!(v.as_str(), "auto" | "tty" | "plain" | "json" | "quiet") {
                        return fail(format!("invalid value for --progress: {v}"));
                    }
                    g.quiet = v == "quiet";
                }
                "--parallel" => match v.parse::<i64>() {
                    Ok(n) => g.parallel = Some(n),
                    Err(_) => return fail(format!("invalid value for --parallel: {v}")),
                },
                _ => {}
            }
        } else {
            match k.as_str() {
                "--dry-run" => g.dry = true,
                "--compatibility" => COMPAT.store(1, SeqCst),
                "--all-resources" => g.all = true,
                "--no-ansi" => ANSI.store(1, SeqCst),
                "--verbose" => {}
                "-h" | "--help" => return usage(0),
                "--version" | "-v" => return version(&[]),
                _ => return fail(format!("unknown flag: {k}")),
            }
        }
    }
    let Some(cmd) = args.get(i) else {
        return usage(1);
    };
    let rest = &args[i + 1..];
    match cmd.as_str() {
        "version" => version(rest),
        "ls" => ls(rest),
        "help" => usage(0),
        _ => run_command(g, cmd, rest),
    }
}

fn usage(code: i32) -> i32 {
    let text = "usage: elfo compose [-f file]... [-p name] [--env-file f] [--profile p] [--project-directory d] [--dry-run] COMMAND\n\
commands: up down ps logs exec run config ls start stop restart kill rm pause unpause top port events images cp create wait version build pull push scale watch attach commit export stats volumes";
    if code == 0 {
        println!("{text}");
    } else {
        eprintln!("{text}");
    }
    code
}

/// The options that take a value, by command; the others are switches.
fn values_of(cmd: &str) -> &'static [&'static str] {
    match cmd {
        "up" => &[
            "--scale",
            "--attach",
            "--no-attach",
            "--exit-code-from",
            "--pull",
            "-t",
            "--timeout",
            "--wait-timeout",
        ],
        "down" => &["--rmi", "-t", "--timeout"],
        "ps" => &["--filter", "--format", "--status"],
        "logs" => &["--tail", "-n", "--since", "--until", "--index"],
        "config" => &["--format", "-o", "--output", "--hash"],
        "stop" | "restart" => &["-t", "--timeout"],
        "kill" => &["-s", "--signal"],
        "start" => &["--wait-timeout"],
        "events" => &["--since", "--until"],
        "images" => &["--format"],
        "pull" => &["--policy"],
        "build" => &["--build-arg", "-m", "--memory", "--ssh"],
        "create" => &["--pull", "--scale"],
        "stats" | "volumes" => &["--format"],
        _ => &[],
    }
}

fn exec_values(cmd: &str) -> &'static [&'static str] {
    match cmd {
        "exec" => &["-e", "--env", "-u", "--user", "-w", "--workdir", "--index"],
        "run" => &[
            "-e",
            "--env",
            "-u",
            "--user",
            "-w",
            "--workdir",
            "--entrypoint",
            "-l",
            "--label",
            "-p",
            "--publish",
            "--name",
            "-v",
            "--volume",
            "--cap-add",
            "--cap-drop",
            "--pull",
        ],
        "port" => &["--index", "--protocol"],
        "attach" => &["--detach-keys", "--index"],
        "commit" => &[
            "-a",
            "--author",
            "-c",
            "--change",
            "-m",
            "--message",
            "--index",
        ],
        "export" => &["-o", "--output", "--index"],
        "cp" => &["--index"],
        _ => &[],
    }
}

fn run_command(g: Global, cmd: &str, rest: &[String]) -> i32 {
    let known = [
        "up", "down", "ps", "logs", "exec", "run", "config", "start", "stop", "restart", "kill",
        "rm", "pause", "unpause", "top", "port", "events", "images", "cp", "create", "wait",
        "build", "pull", "push", "scale", "watch", "attach", "commit", "export", "stats",
        "volumes",
    ];
    if !known.contains(&cmd) {
        return fail(format!("unknown docker command: \"compose {cmd}\""));
    }
    // The services named bring their profiles in.
    let mut g = g;
    g.opts.targets = named_services(cmd, rest);
    if cmd == "config" {
        let mut bits = 0;
        for a in rest {
            bits |= match a.as_str() {
                "--no-interpolate" => resolve::NO_INTERPOLATE,
                "--no-path-resolution" => resolve::NO_PATHS,
                "--no-consistency" => resolve::NO_CONSISTENCY,
                _ => 0,
            };
        }
        resolve::set_mode(bits);
    }
    let r = match resolve::load(&g.opts) {
        Ok(r) => r,
        Err(e) => return fail(e),
    };
    for w in &r.warnings {
        eprintln!("[loader] warning: {w}");
    }
    let ctx = Ctx {
        r,
        g,
        injected: Default::default(),
    };
    let result = match cmd {
        "up" => up(&ctx, rest),
        "down" => down(&ctx, rest),
        "ps" => ps(&ctx, rest),
        "logs" => logs(&ctx, rest),
        "exec" => exec(&ctx, rest),
        "run" => run(&ctx, rest),
        "config" => config(&ctx, rest),
        "start" => start(&ctx, rest),
        "stop" => stop(&ctx, rest),
        "restart" => restart(&ctx, rest),
        "kill" => kill(&ctx, rest),
        "rm" => rm(&ctx, rest),
        "pause" => pause(&ctx, rest, true),
        "unpause" => pause(&ctx, rest, false),
        "top" | "stats" | "wait" => delegate(&ctx, cmd, rest),
        "port" => port(&ctx, rest),
        "events" => events(&ctx, rest),
        "images" => images(&ctx, rest),
        "cp" => cp(&ctx, rest),
        "create" => create(&ctx, rest),
        "build" => build(&ctx, rest),
        "pull" => pull(&ctx, rest),
        "push" => push(&ctx, rest),
        "scale" => scale(&ctx, rest),
        "watch" => watch(&ctx, rest),
        "attach" => attach(&ctx, rest),
        "commit" => commit(&ctx, rest),
        "export" => export(&ctx, rest),
        "volumes" => volumes(&ctx, rest),
        _ => Ok(1),
    };
    match result {
        Ok(code) => code,
        Err(e) => fail(e),
    }
}

/// The service names among the arguments of a command (what is not an option or its value).
fn named_services(cmd: &str, rest: &[String]) -> Vec<String> {
    match cmd {
        // The service is followed by a command or a path: only the first word counts.
        "exec" | "run" | "port" | "attach" | "commit" | "export" => {
            let (_, ops) = engine::split_leading(rest, exec_values(cmd));
            ops.into_iter().take(1).collect()
        }
        "scale" => rest
            .iter()
            .filter_map(|s| s.split_once('=').map(|(n, _)| n.to_string()))
            .collect(),
        "cp" => rest
            .iter()
            .filter_map(|a| a.split_once(':').map(|(n, _)| n.to_string()))
            .filter(|n| n.len() > 1 && !n.contains(['/', '\\']))
            .collect(),
        "config" | "events" | "volumes" => Vec::new(),
        _ => split_flags(rest, values_of(cmd)).1,
    }
}

// ───────────────────────────── the model ─────────────────────────────

fn service<'a>(ctx: &'a Ctx, name: &str) -> Result<&'a [(String, Value)], String> {
    ctx.r
        .service(name)
        .ok_or_else(|| format!("no such service: {name}"))
}

fn text_of<'a>(s: &'a [(String, Value)], key: &str) -> Option<&'a str> {
    get(s, key).and_then(Value::text)
}

fn on(v: Option<&Value>) -> bool {
    v.and_then(Value::text)
        .is_some_and(|t| matches!(t.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"))
}

/// How many containers a service has: `--scale`, `scale`, `deploy.replicas`, else one.
fn replicas(ctx: &Ctx, name: &str) -> Result<u32, String> {
    if let Some((_, n)) = ctx.g.scale.iter().rev().find(|(s, _)| s == name) {
        return Ok(*n);
    }
    let s = service(ctx, name)?;
    let n = text_of(s, "scale")
        .or_else(|| {
            get(s, "deploy")
                .and_then(Value::map)
                .and_then(|d| get(d, "replicas"))
                .and_then(Value::text)
        })
        .map(|t| {
            t.parse::<u32>()
                .map_err(|_| format!("service {name}: invalid number of replicas: {t}"))
        })
        .transpose()?;
    Ok(n.unwrap_or(1))
}

/// (service, condition, required) of what a service depends on.
fn dependencies(ctx: &Ctx, name: &str) -> Vec<(String, String, bool)> {
    let Some(s) = ctx.r.service(name) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(Value::Map(d)) = get(s, "depends_on")
        .cloned()
        .map(|v| normalized("depends_on", v))
    {
        for (dep, o) in d {
            let m = o.map().unwrap_or(&[]);
            let cond = text_of(m, "condition")
                .unwrap_or("service_started")
                .to_string();
            let required = get(m, "required").is_none_or(|v| on(Some(v)));
            out.push((dep, cond, required));
        }
    }
    // Sharing another service's network, PIDs or IPC needs it to run first.
    for key in ["network_mode", "pid", "ipc"] {
        if let Some(n) = text_of(s, key).and_then(|m| m.strip_prefix("service:"))
            && !out.iter().any(|(d, _, _)| d == n)
        {
            out.push((n.to_string(), "service_started".into(), true));
        }
    }
    out
}

/// Services in the order they start (dependencies first). `wanted` empty: all of them.
fn ordered(ctx: &Ctx, wanted: &[String], with_deps: bool) -> Result<Vec<String>, String> {
    let all = &ctx.r.services;
    let mut chosen: Vec<String> = Vec::new();
    let mut todo: Vec<String> = if wanted.is_empty() {
        all.clone()
    } else {
        wanted.to_vec()
    };
    for w in &todo {
        if !all.contains(w) {
            return Err(format!("no such service: {w}"));
        }
    }
    while let Some(n) = todo.pop() {
        if chosen.contains(&n) {
            continue;
        }
        if with_deps {
            for (d, _, _) in dependencies(ctx, &n) {
                if all.contains(&d) {
                    todo.push(d);
                }
            }
        }
        chosen.push(n);
    }
    let mut out: Vec<String> = Vec::new();
    let mut guard = 0;
    while out.len() < chosen.len() && guard <= chosen.len() + 1 {
        guard += 1;
        for n in all {
            if !chosen.contains(n) || out.contains(n) {
                continue;
            }
            let ready = dependencies(ctx, n)
                .iter()
                .all(|(d, _, _)| out.contains(d) || !chosen.contains(d));
            if ready {
                out.push(n.clone());
            }
        }
    }
    if out.len() < chosen.len() {
        return Err("dependency cycle between services".to_string());
    }
    Ok(out)
}

fn unit_name(ctx: &Ctx, svc: &str, n: u32) -> Result<String, String> {
    let s = service(ctx, svc)?;
    match text_of(s, "container_name").filter(|c| !c.is_empty()) {
        Some(c) if replicas(ctx, svc)? > 1 => Err(format!(
            "service {svc}: container_name \"{c}\" cannot be used with more than one replica"
        )),
        Some(c) => Ok(c.to_string()),
        None => {
            let d = separator();
            Ok(format!("{}{d}{svc}{d}{n}", ctx.r.name))
        }
    }
}

/// A container of this project (service and number from its spec).
#[derive(Debug, Clone)]
struct Unit {
    name: String,
    service: String,
    number: u32,
    oneoff: bool,
}

fn units(ctx: &Ctx) -> Vec<Unit> {
    let mut v: Vec<Unit> = c::names()
        .into_iter()
        .filter_map(|n| {
            let s = c::spec(&n);
            (s.get(&format!("label.{LABEL_PROJECT}")) == Some(&ctx.r.name)).then(|| Unit {
                service: s.get("service").cloned().unwrap_or_default(),
                number: s.get("number").and_then(|x| x.parse().ok()).unwrap_or(1),
                oneoff: s
                    .get(&format!("label.{LABEL_ONEOFF}"))
                    .is_some_and(|x| x == "True"),
                name: n,
            })
        })
        .collect();
    v.sort_by(|a, b| (&a.service, a.number).cmp(&(&b.service, b.number)));
    v
}

fn units_of(ctx: &Ctx, services: &[String]) -> Vec<Unit> {
    units(ctx)
        .into_iter()
        .filter(|u| !u.oneoff && (services.is_empty() || services.contains(&u.service)))
        .collect()
}

fn running(name: &str) -> bool {
    c::running(name).is_some()
}

fn say(ctx: &Ctx, text: &str) {
    if !ctx.g.quiet {
        eprintln!("{text}");
    }
}

// ───────────────────────────── providers and models ─────────────────────────────

/// The service a container is made from: with the variables of providers and models.
fn service_doc(ctx: &Ctx, svc: &str) -> Result<Map, String> {
    let mut s: Map = service(ctx, svc)?.to_vec();
    s.retain(|(k, _)| k != "provider" && k != "models");
    let injected = ctx.injected.lock().expect("variables");
    if let Some(vars) = injected.get(svc) {
        let mut env: Map = match get(&s, "environment")
            .cloned()
            .map(|v| normalized("environment", v))
        {
            Some(Value::Map(m)) => m,
            _ => Vec::new(),
        };
        for (k, v) in vars {
            set(&mut env, k, text(v));
        }
        set(&mut s, "environment", Value::Map(env));
    }
    Ok(s)
}

fn inject(ctx: &Ctx, svc: &str, key: String, value: String) {
    let mut injected = ctx.injected.lock().expect("variables");
    injected
        .entry(svc.to_string())
        .or_default()
        .push((key, value));
}

/// The type and options of a provider service (a list repeats the option).
fn provider_of(ctx: &Ctx, svc: &str) -> Option<(String, Vec<(String, String)>)> {
    let p = get(ctx.r.service(svc)?, "provider")?.map()?;
    let kind = text_of(p, "type")?.to_string();
    let mut options = Vec::new();
    for (k, v) in get(p, "options").and_then(Value::map).unwrap_or(&[]) {
        let values = match v {
            Value::List(l) => l.iter().collect(),
            other => vec![other],
        };
        for v in values {
            options.push((k.clone(), v.text().unwrap_or("").to_string()));
        }
    }
    Some((kind, options))
}

/// `up` or `down` of a provider service; after `up` its variables go to the dependents.
fn run_provider(ctx: &Ctx, svc: &str, command: &str) -> Result<(), String> {
    let Some((kind, options)) = provider_of(ctx, svc) else {
        return Ok(());
    };
    let (doing, done) = if command == "up" {
        ("Creating", "Created")
    } else {
        ("Removing", "Removed")
    };
    if ctx.g.dry {
        say(ctx, &format!("Service {svc}  {done} (dry run)"));
        return Ok(());
    }
    say(ctx, &format!("Service {svc}  {doing}"));
    let answer = crate::plugins::provider(
        &kind,
        &ctx.r.name,
        svc,
        command,
        &options,
        &ctx.r.env,
        &|m| say(ctx, &format!("{svc}: {m}")),
    )
    .map_err(|e| format!("service {svc}: {e}"))?;
    say(ctx, &format!("Service {svc}  {done}"));
    if command != "up" {
        return Ok(());
    }
    let prefix = format!("{}_", svc.to_uppercase());
    for other in &ctx.r.services {
        if !dependencies(ctx, other).iter().any(|d| d.0 == svc) {
            continue;
        }
        for (k, v, prefixed) in &answer.variables {
            let k = if *prefixed {
                format!("{prefix}{k}")
            } else {
                k.clone()
            };
            inject(ctx, other, k, v.clone());
        }
    }
    Ok(())
}

/// (service, model, the options of its entry).
type ModelUse<'a> = (&'a String, &'a str, &'a [(String, Value)]);

/// The models these services use: pulled, configured, and their variables set.
fn ensure_models(ctx: &Ctx, services: &[String]) -> Result<(), String> {
    let declared = ctx
        .r
        .doc
        .map()
        .and_then(|d| get(d, "models"))
        .and_then(Value::map)
        .unwrap_or(&[]);
    let mut uses: Vec<ModelUse> = Vec::new();
    for svc in services {
        if let Some(Value::Map(m)) = ctx.r.service(svc).and_then(|s| get(s, "models")) {
            uses.extend(
                m.iter()
                    .map(|(k, o)| (svc, k.as_str(), o.map().unwrap_or(&[]))),
            );
        }
    }
    if uses.is_empty() || ctx.g.dry {
        return Ok(());
    }
    let mut models: BTreeMap<&str, crate::plugins::Model> = BTreeMap::new();
    for (_, key, _) in &uses {
        let d = get(declared, key).and_then(Value::map).unwrap_or(&[]);
        let flags = match get(d, "runtime_flags") {
            Some(Value::List(l)) => l
                .iter()
                .filter_map(|x| x.text())
                .map(String::from)
                .collect(),
            _ => Vec::new(),
        };
        models.insert(
            key,
            crate::plugins::Model {
                model: text_of(d, "model").unwrap_or("").to_string(),
                context_size: text_of(d, "context_size").and_then(|n| n.parse().ok()),
                runtime_flags: flags,
            },
        );
    }
    for m in models.values() {
        crate::plugins::ensure_model(m, &|t| say(ctx, t))?;
    }
    let endpoint = crate::plugins::model_endpoint()?;
    for (svc, key, options) in uses {
        let prefix = key.to_uppercase().replace('-', "_");
        let var = |option: &str, suffix: &str| {
            text_of(options, option)
                .filter(|v| !v.is_empty())
                .map_or_else(|| format!("{prefix}_{suffix}"), str::to_string)
        };
        inject(
            ctx,
            svc,
            var("model_var", "MODEL"),
            models[key].model.clone(),
        );
        inject(ctx, svc, var("endpoint_var", "URL"), endpoint.clone());
    }
    Ok(())
}

// ───────────────────────────── per-container model ─────────────────────────────

/// One `driver_opts` value of a service's network.
fn endpoint_option(o: &Value, key: &str) -> Option<String> {
    let value = get(get(o.map()?, "driver_opts")?.map()?, key)?;
    value.text().map(str::to_string)
}

/// `com.docker.network.endpoint.sysctls` of the service's networks join its `sysctls`, with
/// `IFNAME` replaced by the interface of that network.
fn endpoint_sysctls(s: &mut Map) -> Result<(), String> {
    let Some(Value::Map(nets)) = get(s, "networks") else {
        return Ok(());
    };
    let mut more: Vec<String> = Vec::new();
    for (i, (_, o)) in nets.iter().enumerate() {
        let Some(list) = endpoint_option(o, "com.docker.network.endpoint.sysctls") else {
            continue;
        };
        let interface = endpoint_option(o, "com.docker.network.endpoint.ifname")
            .unwrap_or_else(|| format!("eth{i}"));
        for item in list.split(',') {
            if !item.starts_with("net.") || !item.contains(".IFNAME.") {
                return Err(format!(
                    "unrecognised network interface in sysctl \"{item}\"; represent the \
                     interface name with the string IFNAME"
                ));
            }
            more.push(item.replace(".IFNAME.", &format!(".{interface}.")));
        }
    }
    if more.is_empty() {
        return Ok(());
    }
    let mut all: Vec<Value> = match get(s, "sysctls") {
        Some(Value::List(l)) => l.clone(),
        Some(Value::Map(m)) => m
            .iter()
            .map(|(k, v)| text(&format!("{k}={}", v.text().unwrap_or(""))))
            .collect(),
        _ => Vec::new(),
    };
    all.extend(more.iter().map(|x| text(x)));
    set(s, "sysctls", Value::List(all));
    Ok(())
}

/// The Compose file of one container: its service, with what only the project handles removed.
fn unit_doc(ctx: &Ctx, svc: &str, number: u32, name: &str, oneoff: bool) -> Result<Map, String> {
    let mut s: Map = service_doc(ctx, svc)?;
    // The fixed addresses are the container's; `networks` itself is the project's. A one-off
    // container leaves them to the service.
    if !oneoff && let Some(Value::Map(nets)) = get(&s, "networks").cloned() {
        for key in [
            "ipv4_address",
            "ipv6_address",
            "mac_address",
            "link_local_ips",
            "interface_name",
        ] {
            if let Some(v) = nets.iter().find_map(|(_, o)| get(o.map()?, key)) {
                set(&mut s, key, v.clone());
            }
        }
    }
    endpoint_sysctls(&mut s)?;
    for k in [
        "depends_on",
        "networks",
        "scale",
        "links",
        "external_links",
        "extends",
    ] {
        s.retain(|(x, _)| x != k);
    }
    if let Some(Value::Map(d)) = get(&s, "deploy").cloned() {
        // Replicas are the project's; the rest of `deploy` is the container's.
        let d: Map = d.into_iter().filter(|(k, _)| k != "replicas").collect();
        set(&mut s, "deploy", Value::Map(d));
    }
    set(&mut s, "container_name", text(name));
    let mut labels: Map = match get(&s, "labels").cloned().map(|v| normalized("labels", v)) {
        Some(Value::Map(m)) => m,
        _ => Vec::new(),
    };
    for (k, v) in compose_labels(ctx, svc, number, oneoff) {
        set(&mut labels, &k, text(&v));
    }
    set(&mut s, "labels", Value::Map(labels));
    Ok(s)
}

fn compose_labels(ctx: &Ctx, svc: &str, number: u32, oneoff: bool) -> Vec<(String, String)> {
    let files: Vec<String> = ctx
        .r
        .files
        .iter()
        .map(|f| f.to_string_lossy().into_owned())
        .collect();
    let mut v = vec![
        (LABEL_PROJECT.to_string(), ctx.r.name.clone()),
        (LABEL_SERVICE.to_string(), svc.to_string()),
        (LABEL_NUMBER.to_string(), number.to_string()),
        (
            LABEL_ONEOFF.to_string(),
            if oneoff { "True" } else { "False" }.to_string(),
        ),
        (
            LABEL_WORKDIR.to_string(),
            ctx.r.dir.to_string_lossy().into_owned(),
        ),
        (LABEL_FILES.to_string(), files.join(",")),
        (
            LABEL_VERSION.to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
        ),
    ];
    let deps: Vec<String> = dependencies(ctx, svc)
        .into_iter()
        .map(|(d, cond, _)| format!("{d}:{}:false", cond.trim_start_matches("service_")))
        .collect();
    if !deps.is_empty() {
        v.push((LABEL_DEPENDS.to_string(), deps.join(",")));
    }
    v
}

/// Hash of what makes a container what it is: a change recreates it.
fn config_hash(ctx: &Ctx, svc: &str) -> Result<String, String> {
    let mut s: Map = service_doc(ctx, svc)?;
    for k in ["scale", "container_name", "profiles", "develop"] {
        s.retain(|(x, _)| x != k);
    }
    if let Some(Value::Map(d)) = get(&s, "deploy").cloned() {
        let d: Map = d.into_iter().filter(|(k, _)| k != "replicas").collect();
        set(&mut s, "deploy", Value::Map(d));
    }
    let j = resolve::to_json(&Value::Map(s)).to_string();
    Ok(crate::sha256::hex(j.as_bytes()))
}

/// The network aliases of the service on each of its networks: (network name, aliases).
fn networks_of(ctx: &Ctx, svc: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    let s = service(ctx, svc)?;
    let mut out = Vec::new();
    if text_of(s, "network_mode").is_some() {
        return Ok(out);
    }
    if let Some(Value::Map(m)) = get(s, "networks") {
        for (net, o) in m {
            let mut aliases = vec![svc.to_string()];
            if let Some(Value::List(l)) = o.map().and_then(|o| get(o, "aliases")) {
                aliases.extend(l.iter().filter_map(|x| x.text().map(str::to_string)));
            }
            out.push((net.clone(), aliases));
        }
    }
    Ok(out)
}

/// The name of the volume a `volumes` entry mounts, when it is one of the project's.
fn volume_of(ctx: &Ctx, v: &Value) -> Option<String> {
    let src = match v {
        Value::Scalar(t) => t.split(':').next().unwrap_or("").to_string(),
        Value::Map(m) if text_of(m, "type").unwrap_or("volume") == "volume" => {
            text_of(m, "source").unwrap_or("").to_string()
        }
        _ => return None,
    };
    ctx.r.volumes.iter().any(|d| d.name == src).then_some(src)
}

/// Creates the project's networks and volumes that the chosen services use.
fn ensure_resources(ctx: &Ctx, services: &[String]) -> Result<(), String> {
    let mut used_nets: Vec<String> = Vec::new();
    let mut used_vols: Vec<String> = Vec::new();
    for svc in services {
        let s = service(ctx, svc)?;
        for (n, _) in networks_of(ctx, svc)? {
            if !used_nets.contains(&n) {
                used_nets.push(n);
            }
        }
        if let Some(Value::List(l)) = get(s, "volumes") {
            for v in l {
                if let Some(n) = volume_of(ctx, v)
                    && !used_vols.contains(&n)
                {
                    used_vols.push(n);
                }
            }
        }
    }
    if ctx.g.all {
        for d in &ctx.r.networks {
            if !used_nets.contains(&d.name) {
                used_nets.push(d.name.clone());
            }
        }
        for d in &ctx.r.volumes {
            if !used_vols.contains(&d.name) {
                used_vols.push(d.name.clone());
            }
        }
    }
    for n in used_nets {
        let Some(d) = ctx.r.networks.iter().find(|d| d.name == n) else {
            continue;
        };
        if d.external {
            if !resources::network_exists(&n) {
                return Err(format!(
                    "network {n} declared as external, but could not be found"
                ));
            }
            continue;
        }
        if ctx.g.dry {
            say(ctx, &format!("Network {n}  Created (dry run)"));
            continue;
        }
        let mut labels = d.labels.clone();
        labels.push((LABEL_PROJECT.into(), ctx.r.name.clone()));
        labels.push(("com.docker.compose.network".into(), d.key.clone()));
        if resources::ensure_network(&n, &labels, &d.create)? {
            say(ctx, &format!("Network {n}  Created"));
        }
    }
    for v in used_vols {
        let Some(d) = ctx.r.volumes.iter().find(|d| d.name == v) else {
            continue;
        };
        if d.external && resources::meta_labels("volumes", &v).is_empty() && !ctx.g.dry {
            // Docker fails for a missing external volume; here it is created empty.
        }
        if ctx.g.dry {
            say(ctx, &format!("Volume {v}  Created (dry run)"));
            continue;
        }
        let mut labels = d.labels.clone();
        if !d.external {
            labels.push((LABEL_PROJECT.into(), ctx.r.name.clone()));
            labels.push(("com.docker.compose.volume".into(), d.key.clone()));
        }
        if resources::ensure_volume(&v, &labels, &d.driver_opts)? {
            say(ctx, &format!("Volume {v}  Created"));
        }
    }
    Ok(())
}

/// Creates the record of one container (not started).
fn create_unit(
    ctx: &Ctx,
    svc: &str,
    number: u32,
    name: &str,
    over: Option<&dyn Fn(&mut Map)>,
    oneoff: bool,
) -> Result<(), String> {
    if let Some((_, why)) = ctx.r.unset.iter().find(|u| u.0 == svc) {
        return Err(why.clone());
    }
    let mut s = unit_doc(ctx, svc, number, name, oneoff)?;
    if let Some(f) = over {
        f(&mut s);
    }
    let hash = config_hash(ctx, svc)?;
    let mut nets = networks_of(ctx, svc)?;
    if text_of(&s, "network_mode") == Some("bridge") {
        nets = vec![("bridge".to_string(), Vec::new())];
    }
    let image = text_of(&s, "image").unwrap_or("").to_string();
    let doc_service = {
        let mut m = s.clone();
        // `service:x` is the namespace of that service's first container.
        for key in ["pid", "ipc", "network_mode"] {
            if let Some(other) = text_of(&s, key).and_then(|p| p.strip_prefix("service:")) {
                let first = units(ctx)
                    .into_iter()
                    .find(|u| u.service == other && !u.oneoff)
                    .ok_or_else(|| {
                        format!("service {svc}: {key}: service:{other} is not created")
                    })?;
                set(&mut m, key, text(&format!("container:{}", first.name)));
            }
        }
        let mut typed = resolve::to_typed_json(&Value::Map(m), "service");
        if let Some(mode) = typed["network_mode"]
            .as_str()
            .filter(|m| crate::netns::target_of(m).is_some())
        {
            let mode = crate::netns::resolve(mode).map_err(|e| format!("service {svc}: {e}"))?;
            if let Some(refused) = typed.as_object().and_then(crate::netns::conflict) {
                return Err(format!("service {svc}: {refused}"));
            }
            typed["network_mode"] = serde_json::json!(mode);
        }
        typed
    };
    let mut doc = serde_json::json!({"services": {}});
    doc["services"][svc] = doc_service;
    // SAFETY: a single thread decides the name that anonymous volumes hang from.
    unsafe { std::env::set_var("ELFO_NAME", name) };
    // The check `create` does: a mistake is reported now and not by the start.
    let text = crate::compose::literal_text(&doc);
    crate::compose::parse_service(&text, &ctx.r.name, svc)
        .map_err(|e| format!("service {svc}: {e}"))?;
    c::create(name, "", svc, &ctx.r.name, &image, false)?;
    let result = (|| -> Result<(), String> {
        if !nets.is_empty() {
            let list: Vec<serde_json::Value> = nets
                .iter()
                .map(|(n, a)| serde_json::json!({"name": n, "aliases": a}))
                .collect();
            c::set_spec(
                name,
                "networks",
                &serde_json::Value::Array(list).to_string(),
            );
            if let Some(Value::Map(m)) = get(&s, "networks") {
                for (net, o) in m {
                    if let Some(v) = endpoint_option(o, "com.docker.network.endpoint.ifname") {
                        c::set_spec(name, &format!("ifname:{net}"), &v);
                    }
                }
            }
        }
        // With `none` there is no network, but a namespace that others may join.
        let mut index = None;
        if !nets.is_empty() || text_of(&s, "network_mode") == Some("none") {
            index = Some(resources::container_index(name)?);
        }
        if let Some(i) = index {
            doc["services"][svc]["x-elfo-index"] = serde_json::json!(i.to_string());
            doc["services"][svc]["x-elfo-project"] = serde_json::json!("elfo-net");
        }
        let file = c::dir(name).join("compose.json");
        std::fs::write(&file, crate::compose::literal_text(&doc)).map_err(|e| e.to_string())?;
        c::set_spec(name, "file", &file.to_string_lossy());
        let links: Vec<String> = ["links", "external_links"]
            .iter()
            .filter_map(|k| match get(service(ctx, svc).ok()?, k) {
                Some(Value::List(l)) => Some(l),
                _ => None,
            })
            .flatten()
            .filter_map(Value::text)
            .map(str::to_string)
            .collect();
        if !links.is_empty() {
            c::set_spec(name, "links", &links.join(","));
        }
        c::set_spec(name, "number", &number.to_string());
        c::set_spec(name, "hash", &hash);
        for (k, v) in compose_labels(ctx, svc, number, oneoff) {
            c::set_spec(name, &format!("label.{k}"), &v);
        }
        c::set_spec(name, &format!("label.{LABEL_HASH}"), &hash);
        if let Some(Value::Map(l)) = get(&s, "labels") {
            for (k, v) in l {
                if !k.starts_with("com.docker.compose.") {
                    c::set_spec(name, &format!("label.{k}"), v.text().unwrap_or(""));
                }
            }
        }
        // The command `ps` shows.
        let shown = match get(&s, "command") {
            Some(Value::List(l)) => l
                .iter()
                .filter_map(|x| x.text())
                .collect::<Vec<_>>()
                .join(" "),
            Some(Value::Scalar(t)) => t.clone(),
            _ => String::new(),
        };
        c::set(name, "command", &shown);
        Ok(())
    })();
    if result.is_err() {
        c::remove(name);
    }
    result
}

// ───────────────────────────── images ─────────────────────────────

fn image_exists(image: &str) -> bool {
    crate::images::resolve(image).is_ok()
}

/// The `build` arguments for a service; the context is the last one.
fn build_args_of(
    ctx: &Ctx,
    svc: &str,
    extra: &[(String, String)],
) -> Result<Option<Vec<String>>, String> {
    let s = service(ctx, svc)?;
    let Some(bv) = get(s, "build") else {
        return Ok(None);
    };
    let b = crate::compose::build_of(bv)?;
    let mut a: Vec<String> = Vec::new();
    let image = text_of(s, "image").unwrap_or("").to_string();
    a.push("-t".into());
    a.push(image);
    for t in &b.tags {
        a.push("-t".into());
        a.push(t.clone());
    }
    if !b.inline.is_empty() {
        let dir = c::root().join(".build");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let f = dir.join(format!("{}-{svc}.Dockerfile", ctx.r.name));
        std::fs::write(&f, &b.inline).map_err(|e| e.to_string())?;
        a.push("-f".into());
        a.push(f.to_string_lossy().into_owned());
    } else if !b.dockerfile.is_empty() {
        a.push("-f".into());
        a.push(b.dockerfile.clone());
    }
    for (k, v) in &b.args {
        let v = if v.is_empty() {
            ctx.r
                .env
                .iter()
                .find(|(x, _)| x == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        } else {
            v.clone()
        };
        a.push("--build-arg".into());
        a.push(format!("{k}={v}"));
    }
    for (k, v) in extra {
        a.push("--build-arg".into());
        a.push(format!("{k}={v}"));
    }
    if !b.target.is_empty() {
        a.push("--target".into());
        a.push(b.target.clone());
    }
    for (k, v) in &b.labels {
        a.push("--label".into());
        a.push(format!("{k}={v}"));
    }
    for cf in &b.cache_from {
        a.push("--cache-from".into());
        a.push(cf.clone());
    }
    let single = [("--network", &b.network), ("--shm-size", &b.shm_size)];
    for (flag, v) in single {
        if !v.is_empty() {
            a.push(flag.into());
            a.push(v.clone());
        }
    }
    let hosts: Vec<String> = b
        .extra_hosts
        .iter()
        .map(|(h, ip)| format!("{h}:{ip}"))
        .collect();
    for (flag, list) in [
        ("--cache-to", &b.cache_to),
        ("--add-host", &hosts),
        ("--ulimit", &b.ulimits),
    ] {
        for v in list {
            a.push(flag.into());
            a.push(v.clone());
        }
    }
    if b.no_cache {
        a.push("--no-cache".into());
    }
    if b.pull {
        a.push("--pull".into());
    }
    for (flag, value) in [("--provenance", &b.provenance), ("--sbom", &b.sbom)] {
        if !value.is_empty() {
            a.push(flag.into());
            a.push(value.clone());
        }
    }
    for (id, from) in &b.ssh {
        a.push("--ssh".into());
        a.push(if from.is_empty() {
            id.clone()
        } else {
            format!("{id}={from}")
        });
    }
    for (id, file) in &b.secrets {
        a.push("--secret".into());
        a.push(if file.is_empty() {
            format!("id={id}")
        } else {
            format!("id={id},src={file}")
        });
    }
    for (n, p) in &b.contexts {
        a.push("--build-context".into());
        a.push(format!("{n}={p}"));
    }
    a.push(b.context.clone());
    Ok(Some(a))
}

fn build_service(ctx: &Ctx, svc: &str, extra: &[(String, String)]) -> Result<(), String> {
    let Some(a) = build_args_of(ctx, svc, extra)? else {
        return Ok(());
    };
    if ctx.g.dry {
        say(ctx, &format!("Image {svc}  Built (dry run)"));
        return Ok(());
    }
    say(ctx, &format!("Image {svc}  Building"));
    if crate::builder::command(&a) != 0 {
        return Err(format!("service {svc}: build failed"));
    }
    Ok(())
}

/// Builds or pulls what a service needs, as `up --build/--no-build/--pull` and `pull_policy` say.
/// The pull policy that applies to a service: `--pull` over its `pull_policy`.
fn policy_of(s: &[(String, Value)], pull: &str) -> String {
    if pull.is_empty() {
        text_of(s, "pull_policy").unwrap_or("").to_string()
    } else {
        pull.to_string()
    }
}

/// The image a service without `build` has to pull, if any.
fn wanted_pull(ctx: &Ctx, svc: &str, pull: &str) -> Result<Option<String>, String> {
    let s = service(ctx, svc)?;
    if get(s, "build").is_some() || get(s, "provider").is_some() {
        return Ok(None);
    }
    let image = text_of(s, "image").unwrap_or("").to_string();
    let policy = policy_of(s, pull);
    let exists = image_exists(&image);
    let want = match policy.as_str() {
        "never" if exists => false,
        "never" => return Err(format!("image {image} not found and pull_policy is never")),
        "always" => true,
        "" | "missing" | "if_not_present" | "daily" | "weekly" | "build" => !exists,
        other if other.starts_with("every_") => !exists,
        other => return Err(format!("service {svc}: invalid pull_policy: {other}")),
    };
    Ok(want.then_some(image))
}

/// Pulls the images at the same time, at most `--parallel` of them (no limit by default).
fn pull_many(ctx: &Ctx, images: &[String], ignore: bool) -> Result<(), String> {
    let mut todo: Vec<&String> = images.iter().collect();
    todo.sort();
    todo.dedup();
    let limit = parallel(ctx).min(todo.len()).max(1);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..limit.min(todo.len()) {
            scope.spawn(|| {
                while let Some(image) = todo.get(next.fetch_add(1, SeqCst)) {
                    if let Err(e) = pull_image(ctx, image) {
                        failed.lock().expect("pull errors").push(e);
                    }
                }
            });
        }
    });
    let failed = failed.into_inner().expect("pull errors");
    if ignore {
        for e in &failed {
            eprintln!("[loader] warning: {e}");
        }
        return Ok(());
    }
    failed.into_iter().next().map_or(Ok(()), Err)
}

/// Builds the image of a service with `build`; the others were pulled by `pull_many`.
fn prepare_image(
    ctx: &Ctx,
    svc: &str,
    force_build: bool,
    no_build: bool,
    pull: &str,
) -> Result<(), String> {
    let s = service(ctx, svc)?;
    let image = text_of(s, "image").unwrap_or("").to_string();
    let has_build = get(s, "build").is_some();
    let policy = policy_of(s, pull);
    let exists = image_exists(&image);
    if has_build {
        let want_build = policy == "build" || force_build || !exists;
        if want_build && !no_build {
            return build_service(ctx, svc, &[]);
        }
        if !exists {
            return Err(format!(
                "service {svc}: image {image} is missing and --no-build was given"
            ));
        }
        return Ok(());
    }
    Ok(())
}

fn pull_image(ctx: &Ctx, image: &str) -> Result<(), String> {
    if ctx.g.dry {
        say(ctx, &format!("Image {image}  Pulled (dry run)"));
        return Ok(());
    }
    say(ctx, &format!("Image {image}  Pulling"));
    crate::registry::pull(image, crate::registry::Show::Nothing).map(|_| ())
}

// ───────────────────────────── start and wait ─────────────────────────────

/// Whether the containers of `dep` meet the condition; an error if they never will.
fn condition_met(
    ctx: &Ctx,
    svc: &str,
    dep: &str,
    cond: &str,
    required: bool,
    children: &mut BTreeMap<String, Child>,
) -> Result<bool, String> {
    let members: Vec<Unit> = units_of(ctx, &[dep.to_string()]);
    if members.is_empty() {
        return if required {
            Err(format!("service {svc}: dependency {dep} has no container"))
        } else {
            Ok(true)
        };
    }
    for u in members {
        let exited: Option<i32> = match children.get_mut(&u.name) {
            Some(ch) => ch.try_wait().ok().flatten().map(|s| s.code().unwrap_or(1)),
            None if !running(&u.name) => c::read(&u.name).get("exit").and_then(|e| e.parse().ok()),
            None => None,
        };
        let pid = c::running(&u.name);
        let met = match cond {
            "service_healthy" => match pid {
                Some(p) => status::field(p, "health").as_deref() == Some("healthy"),
                None if exited.is_some() => {
                    return Err(format!(
                        "dependency {dep} failed to start (exit {})",
                        exited.unwrap_or(1)
                    ));
                }
                None => false,
            },
            "service_completed_successfully" => match exited {
                Some(0) => true,
                Some(code) => return Err(format!("dependency {dep} failed (exit {code})")),
                None => false,
            },
            _ => pid.is_some() || exited.is_some(),
        };
        if !met {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Starts the containers of each service of `plan` as soon as what it depends on (within
/// `plan`) is ready, so that services that do not depend on each other start together.
fn start_services(
    ctx: &Ctx,
    mut plan: Vec<(String, Vec<String>)>,
    children: &mut BTreeMap<String, Child>,
) -> Result<(), String> {
    let all: Vec<String> = plan.iter().map(|p| p.0.clone()).collect();
    let at_a_time = parallel(ctx);
    let limit = Instant::now() + Duration::from_secs(600);
    while !plan.is_empty() {
        if engine::interrupted() {
            return Err("interrupted".to_string());
        }
        let mut ready: Vec<(String, String)> = Vec::new();
        let mut at = 0;
        'services: while at < plan.len() && ready.len() < at_a_time {
            let svc = plan[at].0.clone();
            for (dep, cond, required) in dependencies(ctx, &svc) {
                let pending = plan.iter().any(|p| p.0 == dep) || ready.iter().any(|r| r.0 == dep);
                if all.contains(&dep)
                    && (pending
                        || !condition_met(ctx, &svc, &dep, &cond, required, children)
                            .map_err(|e| format!("{svc}: {e}"))?)
                {
                    at += 1;
                    continue 'services;
                }
            }
            let (svc, names) = plan.remove(at);
            ready.extend(names.into_iter().map(|n| (svc.clone(), n)));
        }
        if ready.is_empty() {
            if Instant::now() > limit {
                return Err(format!(
                    "{}: dependencies did not become ready in time",
                    plan[0].0
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let mut started = Vec::new();
        for (svc, name) in ready {
            if running(&name) {
                say(ctx, &format!("Container {name}  Running"));
                continue;
            }
            children.insert(name.clone(), c::start(&name, true)?);
            started.push((svc, name));
        }
        for (svc, name) in started {
            wait_registered(&name);
            run_hooks(ctx, &svc, &name, "post_start")?;
            say(ctx, &format!("Container {name}  Started"));
        }
    }
    Ok(())
}

/// Stops the containers, those that nothing left depends on first, each wave at the same time.
fn stop_units(ctx: &Ctx, units: &[Unit], grace: Option<u64>) {
    let mut left: Vec<&Unit> = units.iter().collect();
    while !left.is_empty() {
        let needed: Vec<String> = left
            .iter()
            .flat_map(|u| {
                dependencies(ctx, &u.service)
                    .into_iter()
                    .map(|d| d.0)
                    .filter(move |d| *d != u.service)
            })
            .collect();
        let (mut wave, rest): (Vec<&Unit>, Vec<&Unit>) =
            left.iter().partition(|u| !needed.contains(&u.service));
        left = rest;
        // A cycle: all that is left goes.
        if wave.is_empty() {
            wave = std::mem::take(&mut left);
        }
        for some in wave.chunks(parallel(ctx)) {
            std::thread::scope(|scope| {
                for u in some {
                    scope.spawn(move || stop_unit(ctx, u, grace));
                }
            });
        }
    }
}

/// `--parallel` or `COMPOSE_PARALLEL_LIMIT`: how many at a time (no limit by default).
fn parallel(ctx: &Ctx) -> usize {
    ctx.g
        .parallel
        .or_else(|| std::env::var("COMPOSE_PARALLEL_LIMIT").ok()?.parse().ok())
        .filter(|&n| n > 0)
        .map_or(usize::MAX, |n| n as usize)
}

/// The service as the one-service parser reads it (hooks, watch rules).
fn manifest_of(ctx: &Ctx, svc: &str) -> Result<crate::compose::Manifest, String> {
    let s = unit_doc(ctx, svc, 1, "x", false)?;
    let mut doc = serde_json::json!({"services": {}});
    doc["services"][svc] = resolve::to_typed_json(&Value::Map(s), "service");
    let t = crate::compose::literal_text(&doc);
    crate::compose::parse_service(&t, &ctx.r.name, svc).map_err(|e| format!("service {svc}: {e}"))
}

fn hooks_of(ctx: &Ctx, svc: &str, key: &str) -> Result<Vec<crate::compose::Hook>, String> {
    let m = manifest_of(ctx, svc)?;
    Ok(if key == "post_start" {
        m.post_start
    } else {
        m.pre_stop
    })
}

fn hook_args(h: &crate::compose::Hook, name: &str) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    if !h.user.is_empty() {
        a.extend(["-u".into(), h.user.clone()]);
    }
    if !h.workdir.is_empty() {
        a.extend(["-w".into(), h.workdir.clone()]);
    }
    for (k, v) in &h.env {
        a.extend(["-e".into(), format!("{k}={v}")]);
    }
    a.push(name.to_string());
    a.extend(h.command.iter().cloned());
    a
}

/// Runs the hooks `post_start` / `pre_stop` inside the container.
fn run_hooks(ctx: &Ctx, svc: &str, name: &str, key: &str) -> Result<(), String> {
    for h in hooks_of(ctx, svc, key)? {
        if ctx.g.dry {
            continue;
        }
        let code = engine::exec(&hook_args(&h, name));
        if code != 0 {
            return Err(format!("service {svc}: {key} hook failed (exit {code})"));
        }
    }
    Ok(())
}

/// Waits until the container is known to the registry (it has started).
fn wait_registered(name: &str) {
    let limit = Instant::now() + Duration::from_secs(15);
    while c::running(name).is_none() && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn stop_unit(ctx: &Ctx, u: &Unit, grace: Option<u64>) {
    if running(&u.name) {
        let _ = run_hooks(ctx, &u.service, &u.name, "pre_stop");
        engine::stop_quietly(&u.name, grace);
        let limit = Instant::now() + Duration::from_secs(30);
        while running(&u.name) && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn remove_unit(u: &Unit) {
    c::remove(&u.name);
}

// ───────────────────────────── up ─────────────────────────────

const UP_FLAGS: &[&str] = &[
    "-d",
    "--detach",
    "--build",
    "--no-build",
    "--force-recreate",
    "--no-recreate",
    "--remove-orphans",
    "--no-deps",
    "--no-start",
    "--wait",
    "--abort-on-container-exit",
    "--abort-on-container-failure",
    "--always-recreate-deps",
    "--attach-dependencies",
    "--no-color",
    "--no-log-prefix",
    "-V",
    "--renew-anon-volumes",
    "--timestamps",
    "--quiet-pull",
    "--quiet-build",
    "-y",
    "--yes",
    "--watch",
    "-w",
    "--menu",
    "--scale",
    "--attach",
    "--no-attach",
    "--exit-code-from",
    "--pull",
    "-t",
    "--timeout",
    "--wait-timeout",
];

fn up(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, values_of("up"));
    unknown(&flags, UP_FLAGS)?;
    let detach = has(&flags, &["-d", "--detach"]) || has(&flags, &["--wait"]);
    let no_start = has(&flags, &["--no-start"]);
    let force = has(&flags, &["--force-recreate"]);
    let no_recreate = has(&flags, &["--no-recreate"]);
    if force && no_recreate {
        return Err("--force-recreate and --no-recreate are incompatible".to_string());
    }
    let exit_from = val(&flags, &["--exit-code-from"]).map(str::to_string);
    let abort = has(&flags, &["--abort-on-container-exit"]) || exit_from.is_some();
    let abort_fail = has(&flags, &["--abort-on-container-failure"]);
    if (abort || abort_fail) && has(&flags, &["-d", "--detach"]) {
        return Err("--abort-on-container-exit and -d are incompatible".to_string());
    }
    let grace: Option<u64> = val(&flags, &["-t", "--timeout"]).and_then(|v| v.parse().ok());
    let pull = val(&flags, &["--pull"]).unwrap_or("").to_string();
    if !pull.is_empty() && !matches!(pull.as_str(), "always" | "missing" | "never" | "build") {
        return Err(format!("invalid --pull policy: {pull}"));
    }
    let mut scale = ctx.g.scale.clone();
    for (k, v) in &flags {
        if k == "--scale" {
            let t = v.clone().unwrap_or_default();
            let (n, c) = t
                .split_once('=')
                .ok_or_else(|| format!("invalid --scale: {t}"))?;
            if !ctx.r.services.contains(&n.to_string()) {
                return Err(format!("no such service: {n}"));
            }
            scale.push((
                n.to_string(),
                c.parse().map_err(|_| format!("invalid --scale: {t}"))?,
            ));
        }
    }
    let ctx = &ctx.with_scale(scale);
    let order = ordered(ctx, &names, !has(&flags, &["--no-deps"]))?;
    ensure_resources(ctx, &order)?;
    // Containers of services the file no longer has.
    let orphans: Vec<Unit> = units(ctx)
        .into_iter()
        .filter(|u| {
            !u.oneoff
                && !ctx.r.services.contains(&u.service)
                && !ctx.r.disabled.contains(&u.service)
        })
        .collect();
    if !orphans.is_empty() {
        if has(&flags, &["--remove-orphans"]) {
            for u in &orphans {
                if !ctx.g.dry {
                    stop_unit(ctx, u, grace);
                    remove_unit(u);
                }
                say(ctx, &format!("Container {}  Removed", u.name));
            }
        } else {
            eprintln!(
                "[loader] warning: found orphan containers ({}) for this project; use --remove-orphans to remove them",
                orphans
                    .iter()
                    .map(|u| u.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    engine::catch_ctrl_c();
    let mut children: BTreeMap<String, Child> = BTreeMap::new();
    let force_build = has(&flags, &["--build"]);
    let no_build = has(&flags, &["--no-build"]);
    let renew = has(&flags, &["-V", "--renew-anon-volumes"]);
    let mut images = Vec::new();
    for svc in &order {
        images.extend(wanted_pull(ctx, svc, &pull)?);
    }
    pull_many(ctx, &images, false)?;
    ensure_models(ctx, &order)?;
    let mut plan = Vec::new();
    for svc in &order {
        if provider_of(ctx, svc).is_some() {
            run_provider(ctx, svc, "up")?;
            continue;
        }
        prepare_image(ctx, svc, force_build, no_build, &pull)?;
        let want = replicas(ctx, svc)?;
        let hash = config_hash(ctx, svc)?;
        let mut current: Vec<Unit> = units_of(ctx, std::slice::from_ref(svc));
        // More than wanted: the highest numbers go.
        while current.len() as u32 > want {
            let u = current.pop().ok_or("replicas")?;
            if !ctx.g.dry {
                stop_unit(ctx, &u, grace);
                remove_unit(&u);
            }
            say(ctx, &format!("Container {}  Removed", u.name));
        }
        let mut names_to_start = Vec::new();
        for n in 1..=want {
            let name = unit_name(ctx, svc, n)?;
            let mine = current.iter().find(|u| u.number == n).cloned();
            let mut recreate = false;
            if let Some(u) = &mine {
                let old = c::spec(&u.name).get("hash").cloned().unwrap_or_default();
                // Also one whose `network_mode` names a container that was recreated.
                let stale = crate::netns::stale(&u.name);
                recreate = force || ((old != hash || renew || stale) && !no_recreate);
                if recreate {
                    if ctx.g.dry {
                        say(ctx, &format!("Container {}  Recreated (dry run)", u.name));
                    } else {
                        stop_unit(ctx, u, grace);
                        remove_unit(u);
                    }
                }
            }
            let exists = mine.is_some() && !recreate;
            if !exists {
                if ctx.g.dry {
                    say(ctx, &format!("Container {name}  Created (dry run)"));
                    continue;
                }
                create_unit(ctx, svc, n, &name, None, false)?;
                say(
                    ctx,
                    &format!(
                        "Container {name}  {}",
                        if mine.is_some() {
                            "Recreated"
                        } else {
                            "Created"
                        }
                    ),
                );
            }
            if no_start {
                continue;
            }
            if ctx.g.dry {
                say(ctx, &format!("Container {name}  Started (dry run)"));
                continue;
            }
            names_to_start.push(name);
        }
        if !names_to_start.is_empty() {
            plan.push((svc.clone(), names_to_start));
        }
    }
    start_services(ctx, plan, &mut children)?;
    if no_start || ctx.g.dry {
        return Ok(0);
    }
    if detach && !abort {
        if has(&flags, &["--wait"]) {
            wait_running(ctx, &order, &mut children, &flags)?;
        } else {
            // A container that fails right away says so.
            std::thread::sleep(Duration::from_millis(300));
            for (n, ch) in &mut children {
                if let Ok(Some(code)) = ch.try_wait() {
                    eprintln!("[loader] {n} exited with {code}");
                }
            }
        }
        if has(&flags, &["--watch", "-w"]) {
            return watch_loop(ctx, &order);
        }
        return Ok(0);
    }
    let no_attach: Vec<String> = flags
        .iter()
        .filter(|(k, _)| k == "--no-attach")
        .filter_map(|(_, v)| v.clone())
        .collect();
    let only: Vec<String> = flags
        .iter()
        .filter(|(k, _)| k == "--attach")
        .filter_map(|(_, v)| v.clone())
        .collect();
    let attach: Vec<Unit> = units_of(ctx, &order)
        .into_iter()
        .filter(|u| {
            !no_attach.contains(&u.service)
                && !detached_in_file(ctx, &u.service)
                && (only.is_empty() || only.contains(&u.service))
        })
        .collect();
    if has(&flags, &["--watch", "-w"]) {
        let ctx2 = ctx.with_scale(Vec::new());
        let order2 = order.clone();
        std::thread::spawn(move || {
            let _ = watch_loop(&ctx2, &order2);
        });
    }
    follow(
        ctx,
        &attach,
        &mut children,
        &FollowOptions {
            abort,
            abort_fail,
            exit_from,
            prefix: !has(&flags, &["--no-log-prefix"]),
            stamps: has(&flags, &["--timestamps"]),
            grace,
        },
    )
}

/// `--wait`: until the containers are running (and healthy, if they have a check).
fn wait_running(
    ctx: &Ctx,
    order: &[String],
    children: &mut BTreeMap<String, Child>,
    flags: &[(String, Option<String>)],
) -> Result<(), String> {
    let secs: u64 = val(flags, &["--wait-timeout"])
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);
    let limit = Instant::now() + Duration::from_secs(secs);
    for u in units_of(ctx, order) {
        loop {
            if let Some(ch) = children.get_mut(&u.name)
                && let Ok(Some(code)) = ch.try_wait()
            {
                // A service that ran and finished well is fine for `--wait`.
                if code.success() {
                    break;
                }
                return Err(format!("container {} exited ({code})", u.name));
            }
            if let Some(p) = c::running(&u.name) {
                match status::field(p, "health").as_deref() {
                    Some("healthy") => break,
                    Some("unhealthy") => {
                        return Err(format!("container {} is unhealthy", u.name));
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            if Instant::now() > limit {
                return Err(format!("timeout waiting for {}", u.name));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

struct FollowOptions {
    abort: bool,
    abort_fail: bool,
    exit_from: Option<String>,
    prefix: bool,
    stamps: bool,
    grace: Option<u64>,
}

/// `attach: false` in the service of the file: `up` does not follow its logs.
fn detached_in_file(ctx: &Ctx, service: &str) -> bool {
    ctx.r
        .doc
        .map()
        .and_then(|m| crate::resolve::get(m, "services"))
        .and_then(|v| v.map())
        .and_then(|m| crate::resolve::get(m, service))
        .and_then(|v| v.map())
        .and_then(|m| crate::resolve::get(m, "attach"))
        .and_then(|v| v.text())
        == Some("false")
}

/// Foreground: prints the containers' output until they all end (or Ctrl+C).
fn follow(
    ctx: &Ctx,
    attach: &[Unit],
    children: &mut BTreeMap<String, Child>,
    o: &FollowOptions,
) -> Result<i32, String> {
    let width = attach.iter().map(|u| u.name.len()).max().unwrap_or(0);
    let mut offsets: BTreeMap<String, u64> = BTreeMap::new();
    let mut code = 0;
    let mut stopping = false;
    let mut finished: Vec<String> = Vec::new();
    loop {
        for u in attach {
            let off = offsets.entry(u.name.clone()).or_insert(0);
            print_prefixed(&u.name, off, width, o.prefix, o.stamps);
        }
        for u in attach {
            if finished.contains(&u.name) {
                continue;
            }
            let Some(ch) = children.get_mut(&u.name) else {
                if !running(&u.name) {
                    finished.push(u.name.clone());
                }
                continue;
            };
            if let Ok(Some(st)) = ch.try_wait() {
                let ec = st.code().unwrap_or(1);
                let off = offsets.entry(u.name.clone()).or_insert(0);
                print_prefixed(&u.name, off, width, o.prefix, o.stamps);
                eprintln!("{} exited with code {ec}", u.name);
                finished.push(u.name.clone());
                if o.exit_from.as_deref() == Some(u.service.as_str()) {
                    code = ec;
                }
                if (o.abort || (o.abort_fail && ec != 0)) && !stopping {
                    if o.exit_from.is_none() && ec != 0 {
                        code = ec;
                    }
                    stopping = true;
                }
            }
        }
        if engine::interrupted() && !stopping {
            eprintln!("Gracefully stopping... (press Ctrl+C again to force)");
            stopping = true;
        }
        if stopping {
            stop_units(ctx, attach, o.grace);
            for u in attach {
                if let Some(ch) = children.get_mut(&u.name) {
                    let _ = ch.wait();
                }
                let off = offsets.entry(u.name.clone()).or_insert(0);
                print_prefixed(&u.name, off, width, o.prefix, o.stamps);
            }
            return Ok(code);
        }
        if finished.len() >= attach.len() {
            return Ok(code);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A stable colour per container: the same name always gets the same one.
fn color_of(name: &str) -> usize {
    name.bytes()
        .fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize))
}

fn print_prefixed(name: &str, offset: &mut u64, width: usize, prefix: bool, stamps: bool) {
    print_window(
        name,
        offset,
        width,
        prefix,
        stamps,
        engine::Window::default(),
    );
}

fn print_window(
    name: &str,
    offset: &mut u64,
    width: usize,
    prefix: bool,
    stamps: bool,
    window: engine::Window,
) {
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut o = stdout.lock();
    for l in c::log_after(name, offset) {
        let Some(line) = window.line(l.at, &l.text, stamps) else {
            continue;
        };
        let _ = if prefix && colored() {
            let c = COLORS[color_of(name) % COLORS.len()];
            writeln!(o, "\x1b[{c}m{name:<width$}  |\x1b[0m {line}")
        } else if prefix {
            writeln!(o, "{name:<width$}  | {line}")
        } else {
            writeln!(o, "{line}")
        };
    }
    let _ = o.flush();
}

// ───────────────────────────── down, stop, start ─────────────────────────────

fn down(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let known = [
        "-v",
        "--volumes",
        "--remove-orphans",
        "--rmi",
        "-t",
        "--timeout",
    ];
    let (flags, names) = split_flags(args, values_of("down"));
    unknown(&flags, &known)?;
    let grace: Option<u64> = val(&flags, &["-t", "--timeout"]).and_then(|v| v.parse().ok());
    let rmi = val(&flags, &["--rmi"]).map(str::to_string);
    if let Some(r) = &rmi
        && !matches!(r.as_str(), "all" | "local")
    {
        return Err(format!("invalid value for --rmi: {r} (all or local)"));
    }
    let selected = !names.is_empty();
    for n in &names {
        if !ctx.r.services.contains(n) && !units(ctx).iter().any(|u| &u.service == n) {
            return Err(format!("no such service: {n}"));
        }
    }
    let mut all = units(ctx);
    let orphan = |u: &Unit| {
        !u.oneoff && !ctx.r.services.contains(&u.service) && !ctx.r.disabled.contains(&u.service)
    };
    if selected {
        all.retain(|u| names.contains(&u.service));
    } else if !has(&flags, &["--remove-orphans"]) {
        let orphans: Vec<&Unit> = all.iter().filter(|u| orphan(u)).collect();
        if !orphans.is_empty() {
            eprintln!(
                "[loader] warning: found orphan containers ({}) for this project; use --remove-orphans to remove them",
                orphans
                    .iter()
                    .map(|u| u.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        all.retain(|u| !orphan(u));
    }
    if ctx.g.dry {
        for u in &all {
            say(ctx, &format!("Container {}  Removed (dry run)", u.name));
        }
        for svc in &ctx.r.services {
            if !selected || names.contains(svc) {
                run_provider(ctx, svc, "down")?;
            }
        }
        return Ok(0);
    }
    // Reverse order of the dependencies.
    let order = ordered(ctx, &[], false).unwrap_or_default();
    all.sort_by_key(|u| {
        std::cmp::Reverse(
            order
                .iter()
                .position(|s| *s == u.service)
                .unwrap_or(usize::MAX),
        )
    });
    for u in &all {
        say(ctx, &format!("Container {}  Stopping", u.name));
    }
    stop_units(ctx, &all, grace);
    for u in &all {
        remove_unit(u);
        say(ctx, &format!("Container {}  Removed", u.name));
    }
    for svc in order.iter().rev() {
        if !selected || names.contains(svc) {
            run_provider(ctx, svc, "down")?;
        }
    }
    if !selected {
        for n in resources::with_label("networks", LABEL_PROJECT, &ctx.r.name) {
            match resources::drop_network(&n) {
                Ok(true) => say(ctx, &format!("Network {n}  Removed")),
                Ok(false) => {}
                Err(e) => eprintln!("[loader] warning: {e}"),
            }
        }
        if has(&flags, &["-v", "--volumes"]) {
            for v in resources::with_label("volumes", LABEL_PROJECT, &ctx.r.name) {
                match resources::drop_volume(&v) {
                    Ok(true) => say(ctx, &format!("Volume {v}  Removed")),
                    Ok(false) => {}
                    Err(e) => eprintln!("[loader] warning: {e}"),
                }
            }
        }
    }
    if let Some(mode) = rmi {
        for svc in &ctx.r.services {
            let s = service(ctx, svc)?;
            let image = text_of(s, "image").unwrap_or("");
            let built = get(s, "build").is_some();
            if image.is_empty() || (mode == "local" && !built) {
                continue;
            }
            if crate::images::rmi(&["-f".into(), image.to_string()]) == 0 {
                say(ctx, &format!("Image {image}  Removed"));
            }
        }
    }
    Ok(0)
}

fn stop(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, values_of("stop"));
    unknown(&flags, &["-t", "--timeout"])?;
    let grace: Option<u64> = val(&flags, &["-t", "--timeout"]).and_then(|v| v.parse().ok());
    let order = ordered(ctx, &names, false)?;
    let mut us = units_of(ctx, &order);
    us.sort_by_key(|u| std::cmp::Reverse(order.iter().position(|s| *s == u.service)));
    if ctx.g.dry {
        for u in &us {
            say(ctx, &format!("Container {}  Stopped (dry run)", u.name));
        }
        return Ok(0);
    }
    for u in &us {
        say(ctx, &format!("Container {}  Stopping", u.name));
    }
    stop_units(ctx, &us, grace);
    for u in &us {
        say(ctx, &format!("Container {}  Stopped", u.name));
    }
    Ok(0)
}

fn start(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, values_of("start"));
    unknown(&flags, &["--wait", "--wait-timeout"])?;
    let order = ordered(ctx, &names, true)?;
    let mut children: BTreeMap<String, Child> = BTreeMap::new();
    let mut plan = Vec::new();
    for svc in &order {
        let us = units_of(ctx, std::slice::from_ref(svc));
        if us.is_empty() {
            return Err(format!("service {svc}: no container (use `compose up`)"));
        }
        if !ctx.g.dry {
            plan.push((svc.clone(), us.into_iter().map(|u| u.name).collect()));
        }
    }
    start_services(ctx, plan, &mut children)?;
    if has(&flags, &["--wait"]) {
        wait_running(ctx, &order, &mut children, &flags)?;
    }
    Ok(0)
}

fn restart(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, values_of("restart"));
    unknown(&flags, &["-t", "--timeout", "--no-deps"])?;
    let grace: Option<u64> = val(&flags, &["-t", "--timeout"]).and_then(|v| v.parse().ok());
    let order = ordered(ctx, &names, false)?;
    if ctx.g.dry {
        return Ok(0);
    }
    let units = units_of(ctx, &order);
    for u in &units {
        say(ctx, &format!("Container {}  Restarting", u.name));
    }
    stop_units(ctx, &units, grace);
    let plan = order
        .iter()
        .map(|svc| {
            let mine = units.iter().filter(|u| &u.service == svc);
            (svc.clone(), mine.map(|u| u.name.clone()).collect())
        })
        .collect();
    start_services(ctx, plan, &mut BTreeMap::new())?;
    Ok(0)
}

fn kill(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, values_of("kill"));
    unknown(&flags, &["-s", "--signal", "--remove-orphans"])?;
    let order = ordered(ctx, &names, false)?;
    let mut code = 0;
    for u in units_of(ctx, &order) {
        let mut a = Vec::new();
        if let Some(s) = val(&flags, &["-s", "--signal"]) {
            a.extend(["-s".to_string(), s.to_string()]);
        }
        a.push(u.name.clone());
        if !ctx.g.dry && running(&u.name) {
            code |= engine::kill(&a);
        }
    }
    Ok(code)
}

fn rm(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, &[]);
    unknown(
        &flags,
        &["-f", "--force", "-s", "--stop", "-v", "--volumes"],
    )?;
    let stop = has(&flags, &["-s", "--stop"]);
    let us = units_of(ctx, &ordered(ctx, &names, false)?);
    let mut removed = 0;
    for u in us {
        if running(&u.name) {
            if stop {
                stop_unit(ctx, &u, None);
            } else {
                eprintln!(
                    "[loader] container {} is running: stop it first (or use -s)",
                    u.name
                );
                continue;
            }
        }
        if ctx.g.dry {
            continue;
        }
        remove_unit(&u);
        say(ctx, &format!("Container {}  Removed", u.name));
        removed += 1;
    }
    if removed == 0 {
        say(ctx, "No stopped containers");
    }
    Ok(0)
}

fn pause(ctx: &Ctx, args: &[String], on: bool) -> Result<i32, String> {
    let (flags, names) = split_flags(args, &[]);
    unknown(&flags, &[])?;
    let order = ordered(ctx, &names, false)?;
    let mut code = 0;
    for u in units_of(ctx, &order) {
        if ctx.g.dry || !running(&u.name) {
            continue;
        }
        code |= engine::pause(std::slice::from_ref(&u.name), on);
    }
    Ok(code)
}

// ───────────────────────────── ps, logs, ls ─────────────────────────────

fn state_of(name: &str) -> &'static str {
    if let Some(p) = c::running(name) {
        if status::get(p, "paused").is_some() {
            "paused"
        } else {
            "running"
        }
    } else if c::exited(&c::read(name)) {
        "exited"
    } else {
        "created"
    }
}

fn ps(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let known = [
        "-a",
        "--all",
        "--filter",
        "--format",
        "--no-trunc",
        "-q",
        "--quiet",
        "--services",
        "--status",
        "--orphans",
    ];
    let (flags, names) = split_flags(args, values_of("ps"));
    unknown(&flags, &known)?;
    let all = has(&flags, &["-a", "--all"]);
    let statuses: Vec<String> = flags
        .iter()
        .filter(|(k, _)| k == "--status")
        .filter_map(|(_, v)| v.clone())
        .collect();
    for s in &statuses {
        if !matches!(
            s.as_str(),
            "paused" | "restarting" | "removing" | "running" | "dead" | "created" | "exited"
        ) {
            return Err(format!("invalid --status: {s}"));
        }
    }
    for n in &names {
        if !ctx.r.services.contains(n) {
            return Err(format!("no such service: {n}"));
        }
    }
    let orphans = val(&flags, &["--orphans"]).is_none_or(|v| v != "false");
    let mut us: Vec<Unit> = units(ctx)
        .into_iter()
        .filter(|u| names.is_empty() || names.contains(&u.service))
        .filter(|u| orphans || ctx.r.services.contains(&u.service))
        .collect();
    us.retain(|u| {
        let st = state_of(&u.name);
        if !statuses.is_empty() {
            return statuses.iter().any(|s| s == st);
        }
        all || st == "running" || st == "paused"
    });
    if has(&flags, &["--services"]) {
        let mut seen: Vec<&str> = Vec::new();
        for u in &us {
            if !seen.contains(&u.service.as_str()) {
                seen.push(&u.service);
                println!("{}", u.service);
            }
        }
        return Ok(0);
    }
    if has(&flags, &["-q", "--quiet"]) {
        for u in &us {
            println!(
                "{}",
                c::read(&u.name).get("id").cloned().unwrap_or_default()
            );
        }
        return Ok(0);
    }
    let trunc = !has(&flags, &["--no-trunc"]);
    let row = |u: &Unit| -> serde_json::Value {
        let st = c::read(&u.name);
        let pid = c::running(&u.name);
        let reg = pid.map(status::all_fields).unwrap_or_default();
        let created: u64 = st.get("created").and_then(|x| x.parse().ok()).unwrap_or(0);
        serde_json::json!({
            "ID": st.get("id").cloned().unwrap_or_default(),
            "Name": u.name,
            "Image": st.get("image").cloned().unwrap_or_default(),
            "Command": st.get("command").cloned().unwrap_or_default(),
            "Project": ctx.r.name,
            "Service": u.service,
            "Created": created,
            "State": state_of(&u.name),
            "Status": c::status_text(&u.name),
            "Health": reg.get("health").cloned().unwrap_or_default(),
            "ExitCode": st.get("exit").and_then(|x| x.parse::<i64>().ok()).unwrap_or(0),
            "Publishers": [],
            "Ports": engine::ports_text(&reg),
        })
    };
    let rows: Vec<serde_json::Value> = us.iter().map(row).collect();
    match val(&flags, &["--format"]) {
        Some("json") => {
            println!("{}", serde_json::Value::Array(rows));
            return Ok(0);
        }
        Some(f) if f != "table" => {
            for r in &rows {
                println!("{}", engine::template_value(f, r));
            }
            return Ok(0);
        }
        _ => {}
    }
    let cell = |r: &serde_json::Value, k: &str| r[k].as_str().unwrap_or("").to_string();
    let mut table: Vec<Vec<String>> = vec![
        [
            "NAME", "IMAGE", "COMMAND", "SERVICE", "CREATED", "STATUS", "PORTS",
        ]
        .iter()
        .map(ToString::to_string)
        .collect(),
    ];
    for r in &rows {
        let mut cmd = cell(r, "Command");
        if !cmd.is_empty() {
            cmd = format!("\"{cmd}\"");
            if trunc && cmd.chars().count() > 20 {
                cmd = format!("{}…\"", cmd.chars().take(19).collect::<String>());
            }
        }
        table.push(vec![
            cell(r, "Name"),
            cell(r, "Image"),
            cmd,
            cell(r, "Service"),
            format!("{} ago", status::since(r["Created"].as_u64().unwrap_or(0))),
            cell(r, "Status"),
            cell(r, "Ports"),
        ]);
    }
    let widths: Vec<usize> = (0..7)
        .map(|i| {
            table
                .iter()
                .map(|r| r[i].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for r in &table {
        let line: Vec<String> = r
            .iter()
            .enumerate()
            .map(|(i, x)| {
                if i == 6 {
                    x.clone()
                } else {
                    format!("{x:<w$}", w = widths[i])
                }
            })
            .collect();
        println!("{}", line.join("   ").trim_end());
    }
    Ok(0)
}

fn logs(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let known = [
        "-f",
        "--follow",
        "--tail",
        "-n",
        "--since",
        "--until",
        "-t",
        "--timestamps",
        "--no-color",
        "--no-log-prefix",
        "--index",
    ];
    let (flags, names) = split_flags(args, values_of("logs"));
    unknown(&flags, &known)?;
    let follow_on = has(&flags, &["-f", "--follow"]);
    let prefix = !has(&flags, &["--no-log-prefix"]);
    let stamps = has(&flags, &["-t", "--timestamps"]);
    let window = engine::Window::parse(val(&flags, &["--since"]), val(&flags, &["--until"]))?;
    let index: Option<u32> = val(&flags, &["--index"]).and_then(|v| v.parse().ok());
    let tail = match val(&flags, &["--tail", "-n"]) {
        Some("all") | None => None,
        Some(n) => Some(
            n.parse::<usize>()
                .map_err(|_| format!("invalid --tail: {n}"))?,
        ),
    };
    let order = ordered(ctx, &names, false)?;
    let us: Vec<Unit> = units_of(ctx, &order)
        .into_iter()
        .filter(|u| index.is_none_or(|i| u.number == i))
        .filter(|u| !c::unreadable(&c::read(&u.name)))
        .collect();
    let width = us.iter().map(|u| u.name.len()).max().unwrap_or(0);
    let mut offsets: BTreeMap<String, u64> = BTreeMap::new();
    for u in &us {
        let off = offsets.entry(u.name.clone()).or_insert(0);
        if let Some(n) = tail {
            *off = c::log_tail(&u.name, n);
        }
    }
    engine::catch_ctrl_c();
    loop {
        for u in &us {
            let off = offsets.entry(u.name.clone()).or_insert(0);
            print_window(&u.name, off, width, prefix, stamps, window);
        }
        if !follow_on || engine::interrupted() || us.iter().all(|u| !running(&u.name)) {
            return Ok(0);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn ls(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &["--filter", "--format"]);
    if let Err(e) = unknown(
        &flags,
        &["-a", "--all", "-q", "--quiet", "--filter", "--format"],
    ) {
        return fail(e);
    }
    if !ops.is_empty() {
        return fail("compose ls: accepts no argument");
    }
    let all = has(&flags, &["-a", "--all"]);
    let mut projects: BTreeMap<String, (Vec<bool>, String)> = BTreeMap::new();
    for n in c::names() {
        let s = c::spec(&n);
        let Some(p) = s.get(&format!("label.{LABEL_PROJECT}")) else {
            continue;
        };
        if s.get(&format!("label.{LABEL_ONEOFF}"))
            .is_some_and(|x| x == "True")
        {
            continue;
        }
        let e = projects.entry(p.clone()).or_default();
        e.0.push(running(&n));
        e.1 = s
            .get(&format!("label.{LABEL_FILES}"))
            .cloned()
            .unwrap_or_default();
    }
    let mut rows = Vec::new();
    for (name, (states, files)) in &projects {
        let up = states.iter().filter(|s| **s).count();
        let down = states.len() - up;
        if !all && up == 0 {
            continue;
        }
        let mut parts = Vec::new();
        if up > 0 {
            parts.push(format!("running({up})"));
        }
        if down > 0 {
            parts.push(format!("exited({down})"));
        }
        rows.push((name.clone(), parts.join(", "), files.clone()));
    }
    for f in flags
        .iter()
        .filter(|(k, _)| k == "--filter")
        .filter_map(|(_, v)| v.as_deref())
    {
        match f.split_once('=') {
            Some(("name", v)) => rows.retain(|r| r.0 == v),
            Some(("status", v)) => rows.retain(|r| r.1.starts_with(v)),
            _ => return fail(format!("invalid filter: {f}")),
        }
    }
    if has(&flags, &["-q", "--quiet"]) {
        for r in &rows {
            println!("{}", r.0);
        }
        return 0;
    }
    match val(&flags, &["--format"]) {
        Some("json") => {
            let v: Vec<serde_json::Value> = rows
                .iter()
                .map(|r| serde_json::json!({"Name": r.0, "Status": r.1, "ConfigFiles": r.2}))
                .collect();
            println!("{}", serde_json::Value::Array(v));
        }
        Some(f) if f != "table" => return fail(format!("invalid format: {f}")),
        _ => {
            let w0 = rows.iter().map(|r| r.0.len()).max().unwrap_or(0).max(4);
            let w1 = rows.iter().map(|r| r.1.len()).max().unwrap_or(0).max(6);
            println!("{:<w0$}   {:<w1$}   CONFIG FILES", "NAME", "STATUS");
            for r in &rows {
                println!("{:<w0$}   {:<w1$}   {}", r.0, r.1, r.2);
            }
        }
    }
    0
}

// ───────────────────────────── config ─────────────────────────────

fn config(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let known = [
        "-q",
        "--quiet",
        "--format",
        "-o",
        "--output",
        "--services",
        "--volumes",
        "--networks",
        "--profiles",
        "--images",
        "--hash",
        "--environment",
        "--no-interpolate",
        "--no-normalize",
        "--no-path-resolution",
        "--no-consistency",
        "--resolve-image-digests",
        "--lock-image-digests",
        "--variables",
        "--models",
    ];
    let (flags, names) = split_flags(args, values_of("config"));
    unknown(&flags, &known)?;
    let services = if names.is_empty() {
        ctx.r.services.clone()
    } else {
        ordered(ctx, &names, false)?
    };
    let raw = has(&flags, &["--no-normalize", "--no-interpolate"]);
    let digests = has(&flags, &["--resolve-image-digests", "--lock-image-digests"]);
    // A key the service parser does not know is an error here, not only at `up`.
    if !raw && !has(&flags, &["--no-consistency"]) {
        for s in &services {
            if provider_of(ctx, s).is_none() {
                manifest_of(ctx, s)?;
            }
        }
    }
    if has(&flags, &["--services"]) {
        for s in &services {
            println!("{s}");
        }
        return Ok(0);
    }
    if has(&flags, &["--volumes"]) {
        for v in &ctx.r.volumes {
            println!("{}", v.key);
        }
        return Ok(0);
    }
    if has(&flags, &["--networks"]) {
        for n in ctx.r.networks.iter().filter(|n| n.used || ctx.g.all) {
            println!("{}", n.key);
        }
        return Ok(0);
    }
    let models = ctx.r.doc.map().and_then(|d| get(d, "models"));
    if has(&flags, &["--models"]) {
        for (_, m) in models.and_then(Value::map).unwrap_or(&[]) {
            if let Some(name) = m.map().and_then(|m| text_of(m, "model")) {
                println!("{name}");
            }
        }
        return Ok(0);
    }
    if has(&flags, &["--profiles"]) {
        for p in all_profiles(ctx) {
            println!("{p}");
        }
        return Ok(0);
    }
    if has(&flags, &["--images"]) {
        for s in &services {
            if let Some(i) = text_of(service(ctx, s)?, "image") {
                println!("{i}");
            }
        }
        return Ok(0);
    }
    if has(&flags, &["--environment", "--variables"]) {
        for (k, v) in &ctx.r.env {
            println!("{k}={v}");
        }
        return Ok(0);
    }
    if let Some(h) = val(&flags, &["--hash"]) {
        let which: Vec<String> = if h == "*" {
            services.clone()
        } else {
            h.split(',').map(str::to_string).collect()
        };
        for s in which {
            println!("{s} {}", config_hash(ctx, &s)?);
        }
        return Ok(0);
    }
    let mut doc: Map = vec![("name".into(), text(&ctx.r.name))];
    let svcs: Map = if raw {
        // As written in the files (merged, with `extends` and `include` applied).
        let all = ctx
            .r
            .raw
            .map()
            .and_then(|m| get(m, "services"))
            .and_then(|v| v.map())
            .unwrap_or(&[]);
        all.iter()
            .filter(|(k, _)| services.contains(k))
            .cloned()
            .collect()
    } else {
        services
            .iter()
            .map(|s| Ok((s.clone(), Value::Map(service(ctx, s)?.to_vec()))))
            .collect::<Result<_, String>>()?
    };
    let mut svcs = svcs;
    if digests {
        for (name, s) in svcs.iter_mut() {
            let Value::Map(m) = s else { continue };
            let Some(image) = text_of(m, "image").map(str::to_string) else {
                continue;
            };
            if image.contains('@') {
                continue;
            }
            let full = crate::store::name_full(&image);
            let d = crate::images::repo_digest(&full).ok_or_else(|| {
                format!("service {name}: failed to resolve the digest of {image}: not pulled from a registry")
            })?;
            let (repo, _) = crate::images::split_name(&image);
            set(m, "image", text(&format!("{repo}@{d}")));
        }
    }
    doc.push(("services".into(), Value::Map(svcs)));
    let nets: Map = ctx
        .r
        .networks
        .iter()
        .filter(|n| n.used || ctx.g.all)
        .map(|n| {
            let mut m: Map = vec![("name".into(), text(&n.name))];
            if n.internal {
                m.push(("internal".into(), text("true")));
            }
            if n.external {
                m.push(("external".into(), text("true")));
            }
            (n.key.clone(), Value::Map(m))
        })
        .collect();
    if !nets.is_empty() {
        doc.push(("networks".into(), Value::Map(nets)));
    }
    let vols: Map = ctx
        .r
        .volumes
        .iter()
        .map(|v| {
            let mut m: Map = vec![("name".into(), text(&v.name))];
            if v.external {
                m.push(("external".into(), text("true")));
            }
            (v.key.clone(), Value::Map(m))
        })
        .collect();
    if !vols.is_empty() {
        doc.push(("volumes".into(), Value::Map(vols)));
    }
    if let Some(m) = models {
        doc.push(("models".into(), m.clone()));
    }
    if has(&flags, &["-q", "--quiet"]) {
        return Ok(0);
    }
    let json = resolve::to_typed_json(&Value::Map(doc), "");
    let out = match val(&flags, &["--format"]).unwrap_or("yaml") {
        "json" => serde_json::to_string_pretty(&json).map_err(|e| e.to_string())?,
        "yaml" => resolve::to_yaml(&json).trim_end().to_string(),
        other => return Err(format!("invalid --format: {other} (yaml or json)")),
    };
    match val(&flags, &["-o", "--output"]) {
        Some(f) => std::fs::write(f, format!("{out}\n")).map_err(|e| format!("{f}: {e}"))?,
        None => println!("{out}"),
    }
    Ok(0)
}

/// The profiles that appear in the files (the resolver drops `profiles:` after it chooses).
fn all_profiles(ctx: &Ctx) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for f in &ctx.r.files {
        let Ok(t) = std::fs::read_to_string(f) else {
            continue;
        };
        let Ok(doc) = crate::yaml::parse(&t) else {
            continue;
        };
        if let Some(Value::Map(s)) = doc.map().and_then(|m| get(m, "services")) {
            for (_, v) in s {
                if let Some(Value::List(p)) = v.map().and_then(|m| get(m, "profiles")) {
                    for x in p {
                        if let Some(t) = x.text()
                            && !out.iter().any(|o| o == t)
                        {
                            out.push(t.to_string());
                        }
                    }
                }
            }
        }
    }
    out.sort();
    out
}

// ───────────────────────────── exec, run, delegates ─────────────────────────────

/// The container of a service (the `--index`th, or the first running one).
fn pick(ctx: &Ctx, svc: &str, index: Option<u32>, need_running: bool) -> Result<Unit, String> {
    if !ctx.r.services.contains(&svc.to_string()) {
        return Err(format!("no such service: {svc}"));
    }
    let us = units_of(ctx, &[svc.to_string()]);
    let found = match index {
        Some(i) => us.into_iter().find(|u| u.number == i),
        None => {
            let mut us = us;
            us.sort_by_key(|u| (!running(&u.name), u.number));
            us.into_iter().next()
        }
    };
    let u = found.ok_or_else(|| format!("service \"{svc}\" is not running"))?;
    if need_running && !running(&u.name) {
        return Err(format!("service \"{svc}\" is not running"));
    }
    Ok(u)
}

fn index_of(flags: &[(String, Option<String>)]) -> Option<u32> {
    val(flags, &["--index"]).and_then(|v| v.parse().ok())
}

fn exec(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let known = [
        "-d",
        "--detach",
        "-e",
        "--env",
        "-u",
        "--user",
        "-w",
        "--workdir",
        "-T",
        "--no-tty",
        "--index",
        "--privileged",
        "-i",
        "--interactive",
        "-t",
        "--tty",
    ];
    let (flags, rest) = engine::split_leading(args, exec_values("exec"));
    unknown(&flags, &known)?;
    let Some((svc, cmd)) = rest.split_first() else {
        return Err("exec: requires a service and a command".to_string());
    };
    if cmd.is_empty() {
        return Err("exec: requires a command".to_string());
    }
    let u = pick(ctx, svc, index_of(&flags), true)?;
    let mut a: Vec<String> = Vec::new();
    for (k, v) in &flags {
        match k.as_str() {
            "-d" | "--detach" => a.push("-d".into()),
            "-e" | "--env" | "-u" | "--user" | "-w" | "--workdir" => {
                a.push(k.clone());
                a.push(v.clone().unwrap_or_default());
            }
            _ => {}
        }
    }
    // As in Compose, standard input and the terminal are on unless turned off.
    if !has(&flags, &["-d", "--detach"]) {
        a.push("-i".into());
        if !has(&flags, &["-T", "--no-tty"]) && std::io::stdin().is_terminal() {
            a.push("-t".into());
        }
    }
    a.push(u.name);
    a.extend(cmd.iter().cloned());
    Ok(engine::exec(&a))
}

/// `top`, `stats`, `wait`: the container command on the containers of the services.
fn delegate(ctx: &Ctx, cmd: &str, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, values_of(cmd));
    let order = ordered(ctx, &names, false)?;
    let us: Vec<Unit> = units_of(ctx, &order);
    if us.is_empty() {
        return Err("no container for these services".to_string());
    }
    let mut code = 0;
    match cmd {
        "top" => {
            for u in &us {
                if !running(&u.name) {
                    continue;
                }
                println!("{}", u.name);
                code |= engine::top(std::slice::from_ref(&u.name));
                println!();
            }
        }
        "stats" => {
            let mut a: Vec<String> = Vec::new();
            for (k, v) in &flags {
                a.push(k.clone());
                a.extend(v.clone());
            }
            a.extend(us.iter().map(|u| u.name.clone()));
            code = engine::stats(&a);
        }
        _ => {
            let names: Vec<String> = us.iter().map(|u| u.name.clone()).collect();
            code = engine::wait(&names);
            if has(&flags, &["--down-project"]) {
                down(ctx, &[])?;
            }
        }
    }
    Ok(code)
}

fn run(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let known = [
        "-d",
        "--detach",
        "--entrypoint",
        "-e",
        "--env",
        "-l",
        "--label",
        "-u",
        "--user",
        "-w",
        "--workdir",
        "-p",
        "--publish",
        "--name",
        "--rm",
        "-T",
        "--no-tty",
        "--no-deps",
        "--service-ports",
        "--use-aliases",
        "-v",
        "--volume",
        "--build",
        "--cap-add",
        "--cap-drop",
        "-i",
        "--interactive",
        "-t",
        "--tty",
        "--quiet",
        "-q",
        "--quiet-pull",
        "--quiet-build",
        "--pull",
        "--remove-orphans",
    ];
    let (flags, rest) = engine::split_leading(args, exec_values("run"));
    unknown(&flags, &known)?;
    let Some((svc, cmd)) = rest.split_first() else {
        return Err("run: requires a service".to_string());
    };
    if get(service(ctx, svc)?, "provider").is_some() {
        return Err(format!(
            "service {svc} is a provider: it has no container to run"
        ));
    }
    let detach = has(&flags, &["-d", "--detach"]);
    let input = engine::is_on(&flags, "-i", engine::is_on(&flags, "--interactive", true));
    let given = |names: &[&str]| flags.iter().rfind(|(k, _)| names.contains(&k.as_str()));
    let tty = match (given(&["-t", "--tty"]), given(&["-T", "--no-tty"])) {
        (Some(_), Some(_)) => {
            return Err("--tty and --no-TTY can't be used together".to_string());
        }
        (Some((k, _)), _) => engine::is_on(&flags, k, true),
        (_, Some((k, _))) => !engine::is_on(&flags, k, true),
        (None, None) => crate::tty::stdout_is_console(),
    };
    if tty && input && !crate::tty::stdin_is_console() {
        return Err("the input device is not a TTY".to_string());
    }
    let deps: Vec<String> = if has(&flags, &["--no-deps"]) {
        Vec::new()
    } else {
        ordered(ctx, std::slice::from_ref(svc), true)?
            .into_iter()
            .filter(|s| s != svc)
            .collect()
    };
    let mut all = deps.clone();
    all.push(svc.clone());
    ensure_resources(ctx, &all)?;
    let pull = val(&flags, &["--pull"]).unwrap_or("");
    let mut images = Vec::new();
    for s in &all {
        images.extend(wanted_pull(ctx, s, if s == svc { pull } else { "" })?);
    }
    pull_many(ctx, &images, false)?;
    prepare_image(ctx, svc, has(&flags, &["--build"]), false, pull)?;
    engine::catch_ctrl_c();
    // The dependencies run as `up` would run them.
    let mut children: BTreeMap<String, Child> = BTreeMap::new();
    let mut plan = Vec::new();
    ensure_models(ctx, &all)?;
    for d in &deps {
        if provider_of(ctx, d).is_some() {
            run_provider(ctx, d, "up")?;
            continue;
        }
        prepare_image(ctx, d, false, false, "")?;
        let mut names = Vec::new();
        for n in 1..=replicas(ctx, d)? {
            let name = unit_name(ctx, d, n)?;
            if !c::exists(&name) {
                create_unit(ctx, d, n, &name, None, false)?;
            }
            if !running(&name) {
                names.push(name);
            }
        }
        plan.push((d.clone(), names));
    }
    start_services(ctx, plan, &mut children)?;
    let limit = Instant::now() + Duration::from_secs(600);
    for (dep, cond, req) in dependencies(ctx, svc) {
        while deps.contains(&dep)
            && provider_of(ctx, &dep).is_none()
            && !condition_met(ctx, svc, &dep, &cond, req, &mut children)?
        {
            if engine::interrupted() || Instant::now() > limit {
                return Err(format!("dependency {dep} did not become ready in time"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let name = match val(&flags, &["--name"]) {
        Some(n) => n.to_string(),
        None => {
            let d = separator();
            format!(
                "{}{d}{svc}{d}run{d}{}",
                ctx.r.name,
                &resources::random_id(svc)[..12]
            )
        }
    };
    let over = |s: &mut Map| {
        if let Some(e) = val(&flags, &["--entrypoint"]) {
            set(s, "entrypoint", Value::List(vec![text(e)]));
            if cmd.is_empty() {
                s.retain(|(k, _)| k != "command");
            }
        }
        if !cmd.is_empty() {
            set(
                s,
                "command",
                Value::List(cmd.iter().map(|x| text(x)).collect()),
            );
        }
        set(s, "tty", text(if tty { "true" } else { "false" }));
        set(s, "stdin_open", text(if input { "true" } else { "false" }));
        if let Some(u) = val(&flags, &["-u", "--user"]) {
            set(s, "user", text(u));
        }
        if let Some(w) = val(&flags, &["-w", "--workdir"]) {
            set(s, "working_dir", text(w));
        }
        let mut env: Map = match get(s, "environment")
            .cloned()
            .map(|v| normalized("environment", v))
        {
            Some(Value::Map(m)) => m,
            _ => Vec::new(),
        };
        for (k, v) in &flags {
            if matches!(k.as_str(), "-e" | "--env") {
                let t = v.clone().unwrap_or_default();
                match t.split_once('=') {
                    Some((a, b)) => set(&mut env, a, text(b)),
                    None => set(&mut env, &t, text(&std::env::var(&t).unwrap_or_default())),
                }
            }
        }
        set(s, "environment", Value::Map(env));
        let mut labels: Map = match get(s, "labels") {
            Some(Value::Map(m)) => m.clone(),
            _ => Vec::new(),
        };
        for (k, v) in &flags {
            if matches!(k.as_str(), "-l" | "--label") {
                let t = v.clone().unwrap_or_default();
                let (a, b) = t.split_once('=').unwrap_or((&t, ""));
                set(&mut labels, a, text(b));
            }
        }
        set(s, "labels", Value::Map(labels));
        // Published ports only on request.
        let mut ports: Vec<Value> = if has(&flags, &["--service-ports"]) {
            match get(s, "ports") {
                Some(Value::List(l)) => l.clone(),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        for (k, v) in &flags {
            if matches!(k.as_str(), "-p" | "--publish") {
                ports.push(text(v.as_deref().unwrap_or("")));
            }
        }
        s.retain(|(k, _)| k != "ports");
        if !ports.is_empty() {
            set(s, "ports", Value::List(ports));
        }
        let mut vols: Vec<Value> = match get(s, "volumes") {
            Some(Value::List(l)) => l.clone(),
            _ => Vec::new(),
        };
        for (k, v) in &flags {
            if matches!(k.as_str(), "-v" | "--volume") {
                vols.push(text(v.as_deref().unwrap_or("")));
            }
        }
        if !vols.is_empty() {
            set(s, "volumes", Value::List(vols));
        }
        for (flag, key) in [("--cap-add", "cap_add"), ("--cap-drop", "cap_drop")] {
            let add: Vec<Value> = flags
                .iter()
                .filter(|(k, _)| k == flag)
                .map(|(_, v)| text(v.as_deref().unwrap_or("")))
                .collect();
            if !add.is_empty() {
                let mut cur = match get(s, key) {
                    Some(Value::List(l)) => l.clone(),
                    _ => Vec::new(),
                };
                cur.extend(add);
                set(s, key, Value::List(cur));
            }
        }
        // A one-off container is not supervised and runs no hooks of the service.
        s.retain(|(k, _)| {
            !matches!(
                k.as_str(),
                "restart" | "post_start" | "pre_stop" | "develop"
            )
        });
    };
    create_unit(ctx, svc, 1, &name, Some(&over), true)?;
    if !has(&flags, &["--use-aliases"])
        && let Some(t) = c::spec(&name).get("networks").cloned()
        && let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&t)
    {
        // Without `--use-aliases` only its own name resolves.
        for e in v.as_array_mut().into_iter().flatten() {
            e["aliases"] = serde_json::json!([]);
        }
        c::set_spec(&name, "networks", &v.to_string());
    }
    if input {
        c::set_spec(&name, "stdin", "1");
        c::set_spec(&name, "stdin_once", "1");
    }
    if has(&flags, &["--rm"]) {
        c::set_spec(&name, "rm", "1");
    }
    if !detach {
        return engine::start_with_client(&name, tty, input);
    }
    c::start(&name, true)?;
    println!("{name}");
    Ok(0)
}

fn port(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, rest) = engine::split_leading(args, exec_values("port"));
    unknown(&flags, &["--index", "--protocol"])?;
    let [svc, p] = rest.as_slice() else {
        return Err("port: requires a service and a port".to_string());
    };
    let u = pick(ctx, svc, index_of(&flags), true)?;
    let port = match val(&flags, &["--protocol"]) {
        Some(proto) if !p.contains('/') => format!("{p}/{proto}"),
        _ => p.clone(),
    };
    Ok(engine::port(&[u.name, port]))
}

fn events(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, values_of("events"));
    unknown(&flags, &["--json", "--since", "--until"])?;
    let mut a: Vec<String> = vec![
        "--filter".into(),
        format!("label={LABEL_PROJECT}={}", ctx.r.name),
    ];
    for n in &names {
        service(ctx, n)?;
        a.push("--filter".into());
        a.push(format!("label={LABEL_SERVICE}={n}"));
    }
    for (k, v) in &flags {
        if k != "--json" {
            a.push(k.clone());
            a.extend(v.clone());
        }
    }
    if has(&flags, &["--json"]) {
        a.push("--format".into());
        a.push("json".into());
    }
    Ok(resources::events(&a))
}

fn images(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, values_of("images"));
    unknown(&flags, &["-q", "--quiet", "--format"])?;
    let order = ordered(ctx, &names, false)?;
    let mut list: Vec<String> = Vec::new();
    for s in &order {
        if let Some(i) = text_of(service(ctx, s)?, "image")
            && !list.contains(&i.to_string())
        {
            list.push(i.to_string());
        }
    }
    let mut a: Vec<String> = Vec::new();
    for (k, v) in &flags {
        a.push(if k == "--quiet" {
            "-q".into()
        } else {
            k.clone()
        });
        a.extend(v.clone());
    }
    let mut code = 0;
    for i in list {
        let mut b = a.clone();
        b.push(i);
        code |= crate::images::images(&b);
    }
    Ok(code)
}

fn cp(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, ops) = engine::split_leading(args, &["--index"]);
    unknown(
        &flags,
        &["--index", "-a", "--archive", "-L", "--follow-link", "--all"],
    )?;
    let [from, to] = ops.as_slice() else {
        return Err("cp: requires a source and a destination".to_string());
    };
    let index = index_of(&flags);
    let map = |s: &str| -> Result<String, String> {
        match s.split_once(':') {
            Some((svc, p)) if ctx.r.services.contains(&svc.to_string()) => {
                let u = pick(ctx, svc, index, true)?;
                Ok(format!("{}:{p}", u.name))
            }
            _ => Ok(s.to_string()),
        }
    };
    let mut a = Vec::new();
    for (k, _) in &flags {
        if matches!(k.as_str(), "-a" | "--archive" | "-L" | "--follow-link") {
            a.push(k.clone());
        }
    }
    a.push(map(from)?);
    a.push(map(to)?);
    Ok(engine::cp(&a))
}

fn create(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let known = [
        "--build",
        "--no-build",
        "--force-recreate",
        "--no-recreate",
        "--remove-orphans",
        "--pull",
        "--scale",
        "-y",
        "--yes",
        "--quiet-pull",
    ];
    let (flags, _) = split_flags(args, values_of("create"));
    unknown(&flags, &known)?;
    let mut a = vec!["--no-start".to_string()];
    a.extend(args.iter().cloned());
    up(ctx, &a)
}

// ───────────────────────────── build, pull, push, scale ─────────────────────────────

fn build(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let known = [
        "--build-arg",
        "--check",
        "-m",
        "--memory",
        "--no-cache",
        "--print",
        "--provenance",
        "--pull",
        "--push",
        "-q",
        "--quiet",
        "--sbom",
        "--ssh",
        "--with-dependencies",
    ];
    let (flags, names) = split_flags(args, values_of("build"));
    unknown(&flags, &known)?;
    let order = ordered(ctx, &names, has(&flags, &["--with-dependencies"]))?;
    let extra: Vec<(String, String)> = flags
        .iter()
        .filter(|(k, _)| k == "--build-arg")
        .filter_map(|(_, v)| v.as_deref())
        .filter_map(|t| {
            t.split_once('=')
                .map(|(a, b)| (a.to_string(), b.to_string()))
        })
        .collect();
    let mut any = false;
    for s in &order {
        if get(service(ctx, s)?, "build").is_none() {
            continue;
        }
        any = true;
        let Some(mut a) = build_args_of(ctx, s, &extra)? else {
            continue;
        };
        let context = a.pop().unwrap_or_default();
        for (flag, out) in [
            ("--no-cache", "--no-cache"),
            ("--pull", "--pull"),
            ("-q", "-q"),
            ("--quiet", "-q"),
        ] {
            if has(&flags, &[flag]) && !a.iter().any(|x| x == out) {
                a.push(out.into());
            }
        }
        a.push(context);
        if ctx.g.dry {
            say(ctx, &format!("Image {s}  Built (dry run)"));
            continue;
        }
        say(ctx, &format!("Image {s}  Building"));
        if crate::builder::command(&a) != 0 {
            return Err(format!("service {s}: build failed"));
        }
        if has(&flags, &["--push"]) {
            push_image(ctx, text_of(service(ctx, s)?, "image").unwrap_or(""))?;
        }
    }
    if !any {
        say(ctx, "No services to build");
    }
    Ok(0)
}

fn pull(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let known = [
        "--ignore-buildable",
        "--ignore-pull-failures",
        "--include-deps",
        "--policy",
        "-q",
        "--quiet",
    ];
    let (flags, names) = split_flags(args, values_of("pull"));
    unknown(&flags, &known)?;
    let order = ordered(ctx, &names, has(&flags, &["--include-deps"]))?;
    let policy = val(&flags, &["--policy"]).unwrap_or("always");
    if !matches!(policy, "always" | "missing") {
        return Err(format!("invalid --policy: {policy}"));
    }
    let ignore = has(&flags, &["--ignore-pull-failures"]);
    let mut images = Vec::new();
    for s in &order {
        let sv = service(ctx, s)?;
        if get(sv, "build").is_some() && has(&flags, &["--ignore-buildable"]) {
            continue;
        }
        let Some(image) = text_of(sv, "image") else {
            continue;
        };
        if policy == "missing" && image_exists(image) {
            continue;
        }
        images.push(image.to_string());
    }
    pull_many(ctx, &images, ignore)?;
    Ok(0)
}

fn push_image(ctx: &Ctx, image: &str) -> Result<(), String> {
    if ctx.g.dry {
        say(ctx, &format!("Image {image}  Pushed (dry run)"));
        return Ok(());
    }
    say(ctx, &format!("Image {image}  Pushing"));
    match crate::images::push(&[image.to_string()]) {
        0 => Ok(()),
        _ => Err(format!("push {image} failed")),
    }
}

fn push(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, &[]);
    unknown(
        &flags,
        &["--ignore-push-failures", "--include-deps", "-q", "--quiet"],
    )?;
    let order = ordered(ctx, &names, has(&flags, &["--include-deps"]))?;
    for s in &order {
        let Some(image) = text_of(service(ctx, s)?, "image") else {
            continue;
        };
        if let Err(e) = push_image(ctx, image) {
            if has(&flags, &["--ignore-push-failures"]) {
                eprintln!("[loader] warning: {e}");
            } else {
                return Err(e);
            }
        }
    }
    Ok(0)
}

fn scale(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, ops) = split_flags(args, &[]);
    unknown(&flags, &["--no-deps"])?;
    if ops.is_empty() {
        return Err("scale: requires SERVICE=REPLICAS".to_string());
    }
    let mut a = vec!["-d".to_string(), "--no-deps".to_string()];
    let mut names = Vec::new();
    for o in &ops {
        let (n, c) = o
            .split_once('=')
            .ok_or_else(|| format!("invalid scale: {o} (use SERVICE=REPLICAS)"))?;
        c.parse::<u32>()
            .map_err(|_| format!("invalid number of replicas: {c}"))?;
        service(ctx, n)?;
        a.push("--scale".into());
        a.push(o.clone());
        names.push(n.to_string());
    }
    a.extend(names);
    up(ctx, &a)
}

fn attach(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, rest) = engine::split_leading(args, exec_values("attach"));
    unknown(
        &flags,
        &["--detach-keys", "--index", "--no-stdin", "--sig-proxy"],
    )?;
    let [svc] = rest.as_slice() else {
        return Err("attach: requires a service".to_string());
    };
    let u = pick(ctx, svc, index_of(&flags), true)?;
    let mut a: Vec<String> = (flags.into_iter())
        .filter(|(k, _)| k != "--index")
        .map(|(k, v)| v.map_or(k.clone(), |v| format!("{k}={v}")))
        .collect();
    a.push(u.name);
    Ok(engine::attach(&a))
}

fn commit(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, rest) = engine::split_leading(args, exec_values("commit"));
    unknown(
        &flags,
        &[
            "-a",
            "--author",
            "-c",
            "--change",
            "-m",
            "--message",
            "-p",
            "--pause",
            "--index",
        ],
    )?;
    let (svc, image) = match rest.as_slice() {
        [s] => (s, None),
        [s, i] => (s, Some(i)),
        _ => {
            return Err("commit: requires a service and optionally a repository[:tag]".to_string());
        }
    };
    let u = pick(ctx, svc, index_of(&flags), true)?;
    let mut a = Vec::new();
    for (k, v) in &flags {
        if k != "--index" {
            a.push(k.clone());
            a.extend(v.clone());
        }
    }
    a.push(u.name);
    a.extend(image.cloned());
    Ok(crate::images::commit(&a))
}

fn export(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, rest) = engine::split_leading(args, exec_values("export"));
    unknown(&flags, &["-o", "--output", "--index"])?;
    let [svc] = rest.as_slice() else {
        return Err("export: requires a service".to_string());
    };
    let u = pick(ctx, svc, index_of(&flags), true)?;
    let mut a = Vec::new();
    if let Some(o) = val(&flags, &["-o", "--output"]) {
        a.extend(["-o".to_string(), o.to_string()]);
    }
    a.push(u.name);
    Ok(engine::export(&a))
}

fn volumes(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, values_of("volumes"));
    unknown(&flags, &["-q", "--quiet", "--format"])?;
    let order = ordered(ctx, &names, false)?;
    let mut used: Vec<String> = Vec::new();
    for s in &order {
        if let Some(Value::List(l)) = get(service(ctx, s)?, "volumes") {
            for v in l {
                if let Some(n) = volume_of(ctx, v)
                    && !used.contains(&n)
                {
                    used.push(n);
                }
            }
        }
    }
    if has(&flags, &["-q", "--quiet"]) {
        for v in &used {
            println!("{v}");
        }
        return Ok(0);
    }
    match val(&flags, &["--format"]) {
        Some("json") => {
            let rows: Vec<serde_json::Value> = used
                .iter()
                .map(|v| serde_json::json!({"Name": v, "Driver": "local"}))
                .collect();
            println!("{}", serde_json::Value::Array(rows));
        }
        _ => {
            println!("{:<10} VOLUME NAME", "DRIVER");
            for v in &used {
                println!("{:<10} {v}", "local");
            }
        }
    }
    Ok(0)
}

fn version(args: &[String]) -> i32 {
    let (flags, _) = split_flags(args, &["-f", "--format"]);
    let v = env!("CARGO_PKG_VERSION");
    if has(&flags, &["--short"]) {
        println!("{v}");
        return 0;
    }
    match val(&flags, &["-f", "--format"]) {
        Some("json") => println!("{}", serde_json::json!({"version": v})),
        Some("pretty") | None => println!("Elfo Compose version {v}"),
        Some(f) => return fail(format!("invalid format: {f}")),
    }
    0
}

// ───────────────────────────── watch ─────────────────────────────

/// A snapshot of what a watched path holds: file → (mtime, size).
fn snapshot(root: &std::path::Path) -> BTreeMap<PathBuf, (u128, u64)> {
    let mut out = BTreeMap::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(p) = todo.pop() {
        let Ok(md) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        // Links are not followed: a watched tree may point anywhere.
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                todo.extend(rd.flatten().map(|e| e.path()));
            }
        } else {
            let t = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            out.insert(p, (t, md.len()));
        }
    }
    out
}

/// Simple globs: `*`, `**`, `?`; a pattern without a slash matches any path segment.
fn glob(pattern: &str, path: &str) -> bool {
    fn m(p: &[char], s: &[char]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some('*'), _) => {
                let double = p.get(1) == Some(&'*');
                let rest = &p[if double { 2 } else { 1 }..];
                let rest = if double && rest.first() == Some(&'/') {
                    &rest[1..]
                } else {
                    rest
                };
                (0..=s.len()).any(|i| (double || !s[..i].contains(&'/')) && m(rest, &s[i..]))
            }
            (Some('?'), Some(c)) if *c != '/' => m(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => m(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let path = path.replace('\\', "/");
    let pat = pattern.trim_start_matches("./").trim_end_matches('/');
    let p: Vec<char> = pat.chars().collect();
    let segs: Vec<&str> = path.split('/').collect();
    if pat.contains('/') {
        // From the root of the watched path, or any folder above the file.
        (0..segs.len()).any(|i| {
            let head: Vec<char> = segs[..=i].join("/").chars().collect();
            m(&p, &head)
        })
    } else {
        segs.iter().any(|s| m(&p, &s.chars().collect::<Vec<_>>()))
    }
}

fn watch(ctx: &Ctx, args: &[String]) -> Result<i32, String> {
    let (flags, names) = split_flags(args, &[]);
    unknown(&flags, &["--no-up", "--prune", "--quiet"])?;
    let order = ordered(ctx, &names, false)?;
    let with_rules: Vec<String> = order
        .iter()
        .filter(|s| watch_rules(ctx, s).is_ok_and(|r| !r.is_empty()))
        .cloned()
        .collect();
    if with_rules.is_empty() {
        return Err(
            "none of the selected services is configured for watch (develop.watch)".to_string(),
        );
    }
    if !has(&flags, &["--no-up"]) {
        let mut a = vec!["-d".to_string()];
        a.extend(names.iter().cloned());
        let code = up(ctx, &a)?;
        if code != 0 {
            return Ok(code);
        }
    }
    watch_loop(ctx, &with_rules)
}

fn watch_rules(ctx: &Ctx, svc: &str) -> Result<Vec<crate::compose::Watch>, String> {
    if get(service(ctx, svc)?, "develop").is_none() {
        return Ok(Vec::new());
    }
    Ok(manifest_of(ctx, svc)?.watch)
}

struct Rule {
    svc: String,
    rule: crate::compose::Watch,
    last: BTreeMap<PathBuf, (u128, u64)>,
}

fn watch_loop(ctx: &Ctx, services: &[String]) -> Result<i32, String> {
    let mut rules: Vec<Rule> = Vec::new();
    for s in services {
        for r in watch_rules(ctx, s)? {
            let last = snapshot(std::path::Path::new(&r.path));
            rules.push(Rule {
                svc: s.clone(),
                rule: r,
                last,
            });
        }
    }
    if rules.is_empty() {
        return Ok(0);
    }
    engine::catch_ctrl_c();
    say(ctx, "watch enabled");
    for r in &rules {
        if r.rule.initial_sync && r.rule.action.starts_with("sync") {
            let all: Vec<PathBuf> = r.last.keys().cloned().collect();
            sync_files(ctx, &r.svc, &r.rule, &all, &[]);
        }
    }
    while !engine::interrupted() {
        std::thread::sleep(Duration::from_millis(500));
        for r in &mut rules {
            let now = snapshot(std::path::Path::new(&r.rule.path));
            let root = PathBuf::from(&r.rule.path);
            let rel = |p: &PathBuf| {
                p.strip_prefix(&root)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .replace('\\', "/")
            };
            let keep = |p: &PathBuf| {
                let rp = rel(p);
                (r.rule.include.is_empty() || r.rule.include.iter().any(|g| glob(g, &rp)))
                    && !r.rule.ignore.iter().any(|g| glob(g, &rp))
            };
            let changed: Vec<PathBuf> = now
                .iter()
                .filter(|(p, v)| r.last.get(*p) != Some(v) && keep(p))
                .map(|(p, _)| p.clone())
                .collect();
            let removed: Vec<PathBuf> = r
                .last
                .keys()
                .filter(|p| !now.contains_key(*p) && keep(p))
                .cloned()
                .collect();
            r.last = now;
            if changed.is_empty() && removed.is_empty() {
                continue;
            }
            let action = r.rule.action.clone();
            say(
                ctx,
                &format!(
                    "{}: {action} ({} changed)",
                    r.svc,
                    changed.len() + removed.len()
                ),
            );
            match action.as_str() {
                "sync" => sync_files(ctx, &r.svc, &r.rule, &changed, &removed),
                "sync+restart" => {
                    sync_files(ctx, &r.svc, &r.rule, &changed, &removed);
                    restart_service(ctx, &r.svc);
                }
                "sync+exec" => {
                    sync_files(ctx, &r.svc, &r.rule, &changed, &removed);
                    if let Some(h) = &r.rule.exec {
                        for u in units_of(ctx, std::slice::from_ref(&r.svc)) {
                            engine::exec(&hook_args(h, &u.name));
                        }
                    }
                }
                "restart" => restart_service(ctx, &r.svc),
                "rebuild" => {
                    if build_service(ctx, &r.svc, &[]).is_ok() {
                        let ctx2 = ctx.with_scale(Vec::new());
                        let _ = up(&ctx2, &["-d".into(), "--no-deps".into(), r.svc.clone()]);
                    }
                }
                other => eprintln!("[loader] watch: unknown action {other}"),
            }
        }
    }
    Ok(0)
}

fn restart_service(ctx: &Ctx, svc: &str) {
    for u in units_of(ctx, &[svc.to_string()]) {
        stop_unit(ctx, &u, None);
        if c::start(&u.name, true).is_ok() {
            wait_registered(&u.name);
        }
    }
}

/// Copies files into the containers of the service (and removes what was removed).
fn sync_files(
    ctx: &Ctx,
    svc: &str,
    rule: &crate::compose::Watch,
    files: &[PathBuf],
    removed: &[PathBuf],
) {
    let root = PathBuf::from(&rule.path);
    let dest_of = |f: &PathBuf| {
        let rel = f
            .strip_prefix(&root)
            .unwrap_or(f)
            .to_string_lossy()
            .replace('\\', "/");
        if rel.is_empty() {
            rule.target.clone()
        } else {
            format!("{}/{rel}", rule.target.trim_end_matches('/'))
        }
    };
    for u in units_of(ctx, &[svc.to_string()]) {
        if !running(&u.name) {
            continue;
        }
        for f in files {
            let dest = dest_of(f);
            if let Some(dir) = dest
                .rsplit_once('/')
                .map(|(d, _)| d)
                .filter(|d| !d.is_empty())
            {
                engine::exec(&[u.name.clone(), "mkdir".into(), "-p".into(), dir.to_string()]);
            }
            engine::cp(&[
                f.to_string_lossy().into_owned(),
                format!("{}:{dest}", u.name),
            ]);
        }
        for f in removed {
            engine::exec(&[u.name.clone(), "rm".into(), "-rf".into(), dest_of(f)]);
        }
    }
}
