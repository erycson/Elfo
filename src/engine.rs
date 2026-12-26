//! The container commands of `docker`: run, create, start, stop, restart, kill, rm, ps, logs,
//! inspect, wait, pause, unpause, top, stats, port, rename, update, events and prune.

use crate::containers as c;
use crate::status;
use serde_json::json;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_ctrl_c(_: u32) -> i32 {
    INTERRUPTED.store(true, SeqCst);
    1
}

pub fn catch_ctrl_c() {
    // SAFETY: the handler only sets a flag.
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl_c), 1);
    }
}

pub fn interrupted() -> bool {
    INTERRUPTED.load(SeqCst)
}

/// How the errors begin that are found while the options are read here, and that in Docker the
/// daemon gives.
const OF_THE_DAEMON: [&str; 7] = [
    "Conflicting options: Nano CPUs",
    "Range of CPUs",
    "Range of blkio",
    "Minimum memory",
    "You should always set the Memory",
    "Your kernel does not support",
    "invalid IPC mode",
];

/// What Docker's client puts before an error of the daemon.
pub const DAEMON: &str = "Error response from daemon: ";

/// `msg` as an error that in Docker comes from the daemon.
pub fn daemon(msg: impl std::fmt::Display) -> String {
    let msg = msg.to_string();
    if msg.starts_with(DAEMON) {
        msg
    } else {
        format!("{DAEMON}{msg}")
    }
}

pub fn no_container(name: &str) -> String {
    daemon(format!("No such container: {name}"))
}

/// Writes an error: those of Docker's daemon as Docker shows them, the others as Elfo's own.
pub fn say(msg: impl std::fmt::Display) {
    let msg = msg.to_string();
    if msg.starts_with(DAEMON) {
        eprintln!("{msg}");
    } else {
        eprintln!("[loader] {msg}");
    }
}

pub fn fail(msg: impl std::fmt::Display) -> i32 {
    say(msg);
    1
}

/// An error in the words of Docker's client, which writes nothing before them.
pub fn client_fail(msg: impl std::fmt::Display) -> i32 {
    eprintln!("{msg}");
    1
}

/// The record a user-given name, id or pid stands for.
pub fn target(s: &str) -> Result<String, String> {
    c::resolve(s).ok_or_else(|| no_container(s))
}

/// Runs `f` for each name; the exit status is 1 if any failed (as Docker does).
fn each(names: &[String], mut f: impl FnMut(&str) -> Result<(), String>) -> i32 {
    let mut code = 0;
    for n in names {
        match f(n) {
            Ok(()) => println!("{n}"),
            Err(e) => code = fail(e),
        }
    }
    code
}

type Flags = Vec<(String, Option<String>)>;

/// Splits options from operands; options in `with_value` take a value.
pub fn split_flags(args: &[String], with_value: &[&str]) -> (Flags, Vec<String>) {
    let (mut flags, mut rest) = (Vec::new(), Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a.starts_with('-') && a.len() > 1 {
            let (k, inline) = match a.split_once('=') {
                Some((k, v)) if a.starts_with("--") => (k.to_string(), Some(v.to_string())),
                _ => (a.clone(), None),
            };
            if with_value.contains(&k.as_str()) {
                let v = inline.or_else(|| it.next().cloned());
                flags.push((k, v));
            } else if !a.starts_with("--")
                && a.len() > 2
                && a[1..].chars().all(|c| c.is_ascii_alphabetic())
            {
                // `-aq`: each letter is an option; the last one may take the value.
                let letters: Vec<char> = a[1..].chars().collect();
                for (j, ch) in letters.iter().enumerate() {
                    let f = format!("-{ch}");
                    if j + 1 == letters.len() && with_value.contains(&f.as_str()) {
                        flags.push((f, it.next().cloned()));
                    } else {
                        flags.push((f, None));
                    }
                }
            } else {
                flags.push((k, inline));
            }
        } else {
            rest.push(a.clone());
        }
    }
    (flags, rest)
}

pub fn has(flags: &[(String, Option<String>)], names: &[&str]) -> bool {
    flags.iter().any(|(k, _)| names.contains(&k.as_str()))
}

pub fn val<'a>(flags: &'a [(String, Option<String>)], names: &[&str]) -> Option<&'a str> {
    flags
        .iter()
        .find(|(k, _)| names.contains(&k.as_str()))
        .and_then(|(_, v)| v.as_deref())
}

pub fn unknown(flags: &Flags, known: &[&str]) -> Result<(), String> {
    match flags.iter().find(|(k, _)| !known.contains(&k.as_str())) {
        Some((k, _)) => Err(format!("unknown option: {k}")),
        None => Ok(()),
    }
}

// ---- run / create ------------------------------------------------------------------------

/// Writes the record of a container for `run`/`create` arguments.
pub fn create_from(args: &[String]) -> Result<(String, bool), String> {
    let r = crate::cli::parse_run(args)?;
    let name = if r.name.is_empty() {
        c::generate_name()
    } else {
        r.name.clone()
    };
    let mut text = crate::cli::compose_text(&r, &name);
    for n in &r.networks {
        if !crate::resources::network_exists(n) {
            return Err(daemon(format!("network {n} not found")));
        }
    }
    // Checked now, so that a mistake is reported by `run` and not by a later `start`.
    // SAFETY: still a single thread (the name is what anonymous volumes hang from).
    unsafe { std::env::set_var("ELFO_NAME", &name) };
    let links: Vec<String> = match crate::compose::parse(&text) {
        Ok(m) => m
            .links
            .iter()
            .map(|(other, alias)| format!("{other}:{alias}"))
            .collect(),
        // As in Docker, a device that is not there fails the start, not the creation.
        Err(e) if e.contains("error gathering device information") => Vec::new(),
        Err(e) => {
            let what = e.strip_prefix("compose: service app: ").unwrap_or(&e);
            let theirs = OF_THE_DAEMON.iter().any(|w| what.starts_with(w));
            return Err(if theirs { daemon(what) } else { e });
        }
    };
    if !r.cidfile.is_empty() && std::path::Path::new(&r.cidfile).exists() {
        return Err(format!(
            "container ID file found, make sure the other container isn't running or delete {}",
            r.cidfile
        ));
    }
    fetch_image(&r.image, &r.pull)?;
    if let Err(e) = c::create(&name, "", "", "", &r.image, r.rm) {
        // Another `run` drew the same random name at the same time: draw again.
        if r.name.is_empty() && c::exists(&name) {
            return create_from(args);
        }
        return Err(e);
    }
    if !links.is_empty() {
        c::set_spec(&name, "links", &links.join(","));
    }
    let mut doc: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if let Some(mode) = doc["services"]["app"]["network_mode"].as_str() {
        // The other container by its id, which a rename does not change.
        let mode = match crate::netns::resolve(mode) {
            Ok(mode) => mode,
            Err(e) => {
                c::remove(&name);
                return Err(e);
            }
        };
        doc["services"]["app"]["network_mode"] = serde_json::json!(mode);
        text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    }
    // `-i`: a later `start -ai` or `attach` has an input to write to.
    if doc["services"]["app"]["stdin_open"] == true {
        c::set_spec(&name, "stdin", "1");
        // Docker's rule: the input of a container created to be attached to ends with the client's.
        if !r.detach {
            c::set_spec(&name, "stdin_once", "1");
        }
    }
    // Without `--network`, the container is on the default bridge.
    let networks = if r.networks.is_empty()
        && matches!(
            doc["services"]["app"]["network_mode"].as_str(),
            None | Some("bridge" | "default")
        ) {
        vec!["bridge".to_string()]
    } else {
        r.networks.clone()
    };
    if !networks.is_empty() {
        let list: Vec<serde_json::Value> = networks
            .iter()
            .map(|n| serde_json::json!({"name": n, "aliases": r.aliases}))
            .collect();
        c::set_spec(
            &name,
            "networks",
            &serde_json::Value::Array(list).to_string(),
        );
    }
    // With `none` there is no network, but a namespace that others may join.
    if !networks.is_empty() || doc["services"]["app"]["network_mode"] == "none" {
        let index = crate::resources::container_index(&name)?;
        doc["services"]["app"]["x-elfo-index"] = serde_json::json!(index.to_string());
        doc["services"]["app"]["x-elfo-project"] = serde_json::json!("elfo-net");
        text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    }
    let file = c::dir(&name).join("compose.json");
    std::fs::write(&file, text).map_err(|e| e.to_string())?;
    c::set_spec(&name, "file", &file.to_string_lossy());
    c::set(&name, "command", &shown_command(&r.image, args));
    if !r.cidfile.is_empty() {
        let id = c::read(&name).get("id").cloned().unwrap_or_default();
        std::fs::write(&r.cidfile, id)
            .map_err(|e| format!("failed to create the container ID file: {e}"))?;
    }
    Ok((name, r.detach))
}

/// The forms with `-f` take the image from the command line or from the Compose file. A missing
/// one is downloaded, as Docker does, following the file's `pull_policy`.
pub fn fetch_for_file(args: &[String]) -> Result<(), String> {
    // A mistake in the arguments or in the file is reported by `run` itself.
    let Ok(input) = crate::image::Input::parse(args) else {
        return Ok(());
    };
    let Ok(compose) = input.compose() else {
        return Ok(());
    };
    let image = match (&input.image, &compose, &input.compose) {
        (Some(i), ..) => i.clone(),
        (None, Some(m), Some((_, dir))) if !dir.join(&m.image).is_file() => m.image.clone(),
        _ => return Ok(()),
    };
    // Something written as a path is a file that is missing, not a name in a registry.
    if image.is_empty()
        || image.starts_with(['.', '/'])
        || image.contains('\\')
        || image.ends_with(".tar")
    {
        return Ok(());
    }
    let policy = match compose.as_ref().map(|c| c.pull_policy.as_str()) {
        Some("never") => "never",
        // A container that already exists (`start`) keeps the image it has.
        Some("always") if crate::status::current_id().is_none() => "always",
        _ => "missing",
    };
    fetch_image(&image, policy)
}

/// `--pull`: an image that is a name and is not here is downloaded first, as Docker does.
fn fetch_image(image: &str, policy: &str) -> Result<(), String> {
    let here = crate::images::resolve(image).is_ok();
    // A file or folder given in place of an image name is used as it is.
    if std::path::Path::new(image).exists() || (here && policy != "always") {
        return Ok(());
    }
    if policy == "never" {
        return Err(daemon(format!("No such image: {image}")));
    }
    if !here {
        let (repo, tag) = crate::images::split_name(image);
        eprintln!("Unable to find image '{repo}:{tag}' locally");
    }
    crate::registry::pull(image, crate::registry::Show::Run).map(|_| ())
}

/// `--detach-keys`.
pub fn detach_keys(keys: &str) -> Result<Vec<u8>, String> {
    crate::attach::detach_keys(keys).map_err(|e| format!("invalid detach keys ({keys}): {e}"))
}

/// The `COMMAND` column of `ps`: entrypoint and command, those of the run over the image's.
fn shown_command(image: &str, args: &[String]) -> String {
    let Ok(r) = crate::cli::parse_run(args) else {
        return String::new();
    };
    let words = |key: &str| -> Vec<String> {
        r.service[key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let config = crate::images::config(image).unwrap_or_default();
    let (mut entry, mut cmd) = (words("entrypoint"), words("command"));
    if entry.is_empty() {
        entry = config.entrypoint;
        if cmd.is_empty() {
            cmd = config.cmd;
        }
    }
    entry.extend(cmd);
    entry.join(" ")
}

pub fn create(args: &[String]) -> i32 {
    match create_from(args) {
        Ok((n, _)) => {
            println!("{}", c::read(&n).get("id").cloned().unwrap_or(n));
            0
        }
        Err(e) => {
            fail(&e);
            if misused(args, &e) { 125 } else { 1 }
        }
    }
}

/// Are the arguments of `run` or `create`, which failed with `error`, wrong by themselves? Those
/// that Docker's client accepts are for the daemon to refuse.
fn misused(args: &[String], error: &str) -> bool {
    !error.starts_with(DAEMON) && crate::cli::parse_run(args).is_err()
}

/// The status of a `run` whose container could not be made because of `error`.
fn not_created(args: &[String], error: &str) -> i32 {
    fail(error);
    if misused(args, error) {
        125
    } else {
        c::start_status(error)
    }
}

/// `run -d`: creates and starts it detached; prints its id.
pub fn run_detached(args: &[String]) -> i32 {
    let name = match create_from(args) {
        Ok((name, _)) => name,
        Err(e) => return not_created(args, &e),
    };
    // Read first: with `--rm`, a start that fails takes the record with it.
    let id = c::read(&name).get("id").cloned().unwrap_or(name.clone());
    let started = c::start(&name, true);
    // As Docker, the id of the created container is printed even if it did not start.
    println!("{id}");
    match started {
        Ok(_) => 0,
        Err(e) => {
            fail(&e);
            c::start_status(&e)
        }
    }
}

/// `run` of a step of a build: the record is created and the arguments become `run -f <file>`; the
/// caller carries on in this process, whose end ends the step.
pub fn run_foreground(args: &[String]) -> Result<Vec<String>, String> {
    let (name, _) = create_from(args)?;
    // As Docker, a start that fails leaves the container created.
    if let Err(e) = crate::netns::join(&name) {
        if c::spec(&name).get("rm").is_some_and(|r| r == "1") {
            c::remove(&name);
        }
        return Err(daemon(e));
    }
    // SAFETY: still a single thread, before any loader work.
    unsafe {
        // Of the container this one was asked for from, if any.
        for var in c::OF_A_START {
            std::env::remove_var(var);
        }
        std::env::set_var("ELFO_NAME", &name);
        std::env::set_var(crate::sandbox::VAR_TEE_LOG, c::log_path(&name));
    }
    Ok(vec![
        "run".into(),
        "-f".into(),
        c::spec(&name).get("file").cloned().unwrap_or_default(),
    ])
}

/// As with Docker, a container and its input and output are not of the client, which is attached to
/// them: it may detach or be gone, and the container goes on. A step of a build is of the build.
pub fn runs_apart() -> bool {
    std::env::var_os("ELFO_DUMP").is_none()
}

/// Foreground `run`.
pub fn run_attached(args: &[String]) -> i32 {
    let begin = || -> Result<Session, String> {
        let r = crate::cli::parse_run(args)?;
        let mut session = Session {
            name: String::new(),
            tty: r.service["tty"] == true,
            input: r.service["stdin_open"] == true,
            // Docker's `run` sends every signal on, with a terminal too.
            proxy: r.service["x-elfo-sig-proxy"] != false,
            keys: detach_keys(&r.detach_keys)?,
        };
        if !session.tty || !session.input || crate::tty::stdin_is_console() {
            session.name = create_from(args)?.0;
        }
        Ok(session)
    };
    let session = match begin() {
        Ok(s) if s.name.is_empty() => return client_fail("the input device is not a TTY"),
        Ok(s) => s,
        Err(e) => return not_created(args, &e),
    };
    session.start().unwrap_or_else(|e| {
        fail(&e);
        c::start_status(&e)
    })
}

/// Starts the container `name` with this client attached and sends every signal on, as
/// `compose run` does. Returns the status it ended with, or 0 if the keys detached the client.
pub fn start_with_client(name: &str, tty: bool, input: bool) -> Result<i32, String> {
    let session = Session {
        name: name.to_string(),
        tty,
        input,
        proxy: true,
        keys: detach_keys("")?,
    };
    session.start()
}

/// Whether `run`'s arguments are Docker's: options before the image, or an image by name, as in
/// `run alpine sh`. A file given in place of the image, or followed by `-f`, is Elfo's own form.
pub fn docker_style(args: &[String]) -> bool {
    match args.first() {
        Some(a) if a.starts_with('-') => a != "-f",
        Some(a) => !std::path::Path::new(a).is_file() && args.get(1).is_none_or(|s| s != "-f"),
        None => false,
    }
}

pub fn detach_requested(args: &[String]) -> bool {
    crate::cli::parse_run(args).is_ok_and(|r| r.detach)
}

// ---- start / stop / ... --------------------------------------------------------------------

/// A flag that `--flag` turns on and `--flag=false` off.
pub fn is_on(flags: &Flags, name: &str, default: bool) -> bool {
    (flags.iter().rfind(|(k, _)| k == name)).map_or(default, |(_, v)| {
        !matches!(v.as_deref(), Some("false" | "0"))
    })
}

pub fn start(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &["--detach-keys"]);
    if let Err(e) = unknown(
        &flags,
        &["-a", "--attach", "-i", "--interactive", "--detach-keys"],
    ) {
        return fail(e);
    }
    let input = has(&flags, &["-i", "--interactive"]);
    if input || has(&flags, &["-a", "--attach"]) {
        return match names.as_slice() {
            [n] => start_attached(n, input, val(&flags, &["--detach-keys"]).unwrap_or("")),
            _ => client_fail("you cannot start and attach multiple containers at once"),
        };
    }
    let mut failed = Vec::new();
    let code = each(&names, |n| {
        let started = target(n).and_then(|name| match c::running(&name) {
            Some(p) if status::paused(p) => Err(daemon(START_PAUSED)),
            Some(_) => Ok(()),
            None => c::start(&name, true).map(|_| ()),
        });
        if started.is_err() {
            failed.push(n.to_string());
        }
        started
    });
    if !failed.is_empty() {
        client_fail(format!(
            "Error: failed to start containers: {}",
            failed.join(", ")
        ));
    }
    code
}

/// What the daemon says to `start` of a paused container.
pub const START_PAUSED: &str = "cannot start a paused container, try unpause instead";
/// What the client says to `attach` to one, and to one that does not run.
const ATTACH_PAUSED: &str = "You cannot attach to a paused container, unpause it first";
const ATTACH_STOPPED: &str = "You cannot attach to a stopped container, start it first";
const ATTACH_RESTARTING: &str =
    "You cannot attach to a restarting container, wait until it is running";

/// `start -a`/`-i`: the output of the run it starts, and with `-i` the input.
fn start_attached(n: &str, input: bool, keys: &str) -> i32 {
    let begin = || {
        let keys = detach_keys(keys)?;
        let name = target(n)?;
        let tty = service_doc(&name)["tty"] == true;
        Ok::<_, String>(Session {
            tty,
            input: input && c::takes_input(&name),
            // With a terminal, what the keys mean is for it to say.
            proxy: !tty,
            keys,
            name,
        })
    };
    let session = match begin() {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    match c::running(&session.name) {
        Some(p) if status::paused(p) => fail(daemon(attach_paused(&session.name))),
        Some(p) => session.join(p),
        None => session.start().unwrap_or_else(fail),
    }
}

/// The container signals are sent on to.
static PROXY: Mutex<Option<String>> = Mutex::new(None);
/// The keys that detach were typed.
static DETACHED: AtomicBool = AtomicBool::new(false);

/// What happens to the client's window happens to the container, as the signal it would be.
unsafe extern "system" fn on_client_event(event: u32) -> i32 {
    // ^C, ^Break, the window closed; the session or Windows ending.
    let signal = match event {
        0 => 2,
        1 => 3,
        2 => 1,
        _ => 15,
    };
    let name = PROXY.lock().ok().and_then(|n| n.clone());
    match name {
        Some(name) => {
            if let Some(pid) = c::running(&name) {
                status::signal_id(pid, signal);
                announce_with(Some(&name), "kill", &[("signal", &signal.to_string())]);
            }
        }
        // The client goes and leaves the container running.
        None if event <= 1 => {
            crate::tty::restore_now();
            std::process::exit(130);
        }
        None => {}
    }
    // Of a window that was closed, Windows ends the process now.
    1
}

/// A client attached to a container: `run -t`, `start -a` and `attach`.
struct Session {
    name: String,
    tty: bool,
    input: bool,
    proxy: bool,
    keys: Vec<u8>,
}

impl Session {
    fn wants(&self) -> crate::attach::Wants {
        crate::attach::Wants {
            stdin: self.input,
            stdout: true,
            stderr: true,
        }
    }

    /// Starts the container with this client attached, and stays until it ends or detaches.
    fn start(&self) -> Result<i32, String> {
        let pipe = crate::attach::pipe_name();
        let size = match self.tty {
            true => crate::tty::window_size(),
            false => (0, 0),
        };
        let started = Arc::new(AtomicBool::new(false));
        let connecting = {
            let (pipe, wants, started) = (pipe.clone(), self.wants(), started.clone());
            let name = self.name.clone();
            std::thread::spawn(move || {
                let attachment = loop {
                    let last = started.load(SeqCst);
                    match crate::attach::Attachment::connect(&pipe, wants) {
                        Ok(a) => break a,
                        Err(_) if last => return None,
                        Err(_) => std::thread::sleep(Duration::from_millis(1)),
                    }
                };
                // A start that fails is over once those attached have everything, and nobody is
                // to read it here: this one leaves.
                while !started.load(SeqCst) {
                    if c::start_error(&c::read(&name)).is_some() {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Some(attachment)
            })
        };
        let awaited = crate::attach::await_these(&pipe, 1, size);
        let mut log = c::LogTail::new(&self.name, true);
        let child = c::start_awaited(&self.name, true, Some(&awaited));
        started.store(true, SeqCst);
        let attachment = connecting.join().ok().flatten();
        let child = child?;
        let attachment = attachment.ok_or("could not attach to the container")?;
        let _ = std::io::stderr().write_all(log.preamble().as_bytes());
        if self.tty {
            self.follow_size(size);
        }
        Ok(self.converse(&attachment, None, Some(child)))
    }

    /// Attaches to the container that runs in `pid`.
    fn join(&self, pid: u32) -> i32 {
        let ran = status::get(pid, "run_end");
        // Between two runs of a restart policy.
        if status::get(pid, "died").is_some() {
            return client_fail(ATTACH_RESTARTING);
        }
        let limit = Instant::now() + Duration::from_secs(10);
        let attachment = loop {
            let pipe = status::get(pid, crate::attach::FIELD);
            // One that an older version started may have none.
            if pipe.is_none() && status::is_up(pid) {
                break None;
            }
            match pipe.map(|p| crate::attach::Attachment::connect(&p, self.wants())) {
                Some(Ok(a)) => break Some(a),
                _ if Instant::now() > limit || c::running(&self.name) != Some(pid) => break None,
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        let Some(attachment) = attachment else {
            let attached = Attached::new(&self.name);
            return attach_output(&self.name, self.proxy, attached);
        };
        announce(Some(&self.name), "attach");
        if self.tty && crate::tty::stdout_is_console() {
            // Another size first, so that a program that was there already draws its screen again.
            let (rows, cols) = crate::tty::window_size();
            resize(&self.name, u64::from(rows) + 1, u64::from(cols) + 1);
            let name = self.name.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(250));
                resize(&name, rows.into(), cols.into());
            });
            self.follow_size((rows, cols));
        }
        self.converse(&attachment, ran, None)
    }

    fn follow_size(&self, size: (u16, u16)) {
        let name = self.name.clone();
        crate::tty::watch_size(size, move |(rows, cols)| {
            resize(&name, rows.into(), cols.into());
        });
    }

    /// Shows the output and sends the input until the container ends or the client detaches.
    /// `ran`: the restart policy's runs that were over before.
    fn converse(
        &self,
        to: &crate::attach::Attachment,
        ran: Option<String>,
        child: Option<std::process::Child>,
    ) -> i32 {
        if self.proxy {
            *PROXY.lock().expect("proxy mutex poisoned") = Some(self.name.clone());
        }
        // SAFETY: a function with the signature of a console handler. The first call undoes what a
        // shell that starts a program in the background may have set: `^C` counts here all the same.
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0);
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_client_event), 1);
        }
        if self.tty {
            crate::tty::grab_console(self.input);
        }
        if self.input {
            let (to, tty) = (to.clone(), self.tty);
            let mut escape = crate::attach::Escape::new(self.keys.clone());
            std::thread::spawn(move || {
                if tty {
                    crate::tty::read_keyboard(|keys| {
                        let (typed, detach) = escape.pass(keys);
                        let taken = typed.is_empty() || to.type_in(&typed);
                        if detach {
                            DETACHED.store(true, SeqCst);
                            to.leave();
                        }
                        taken && !detach
                    });
                } else {
                    let mut buf = vec![0u8; 64 << 10];
                    let mut from = std::io::stdin().lock();
                    while let Ok(n @ 1..) = from.read(&mut buf)
                        && to.type_in(&buf[..n])
                    {}
                }
                if !DETACHED.load(SeqCst) {
                    to.end_input();
                }
            });
        }
        let mut shown = true;
        let code = to.follow(|stream, data| {
            shown = if stream == crate::attach::STDERR {
                let mut e = std::io::stderr().lock();
                e.write_all(data).and_then(|()| e.flush()).is_ok()
            } else {
                let mut o = std::io::stdout().lock();
                o.write_all(data).and_then(|()| o.flush()).is_ok()
            };
            shown
        });
        let code = if DETACHED.load(SeqCst) {
            announce(Some(&self.name), "detach");
            0
        } else if !shown {
            // Nobody reads it any more: the client goes, as Docker's.
            to.leave();
            1
        } else {
            self.ended(code, ran.as_deref(), child)
        };
        crate::tty::restore();
        code
    }

    /// Waits until the run is over for everybody (its record written, with `--rm` removed) and
    /// says how it ended: `code`, or without one what the record or the process says.
    fn ended(
        &self,
        code: Option<i32>,
        ran: Option<&str>,
        child: Option<std::process::Child>,
    ) -> i32 {
        let limit = code.map(|_| Instant::now() + Duration::from_secs(15));
        let mut recorded = None;
        while let Some(pid) = c::running(&self.name) {
            let end = status::get(pid, "run_end").filter(|e| Some(e.as_str()) != ran);
            if let Some(end) = end {
                recorded = end.rsplit(' ').next().and_then(|c| c.parse().ok());
                break;
            }
            if limit.is_some_and(|l| Instant::now() > l) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        code.or(recorded)
            .or_else(|| c::read(&self.name).get("exit").and_then(|e| e.parse().ok()))
            .or_else(|| child?.wait().ok()?.code())
            .unwrap_or(137)
    }
}

/// The way to follow a container that has no pipe to attach to: its log, from where it was.
struct Attached {
    /// `run_end` as it was: the restart policy's runs that are over already.
    ran: Option<String>,
    log: c::LogTail,
}

impl Attached {
    fn new(name: &str) -> Attached {
        Attached {
            ran: c::running(name).and_then(|p| status::get(p, "run_end")),
            log: c::LogTail::new(name, true),
        }
    }

    /// Writes what is new, up to `limit`, each stream to its own.
    fn print(&mut self, limit: u64) {
        for (stderr, bytes) in self.log.read(limit) {
            let _ = if stderr {
                let mut e = std::io::stderr().lock();
                e.write_all(&bytes).and_then(|()| e.flush())
            } else {
                let mut o = std::io::stdout().lock();
                o.write_all(&bytes).and_then(|()| o.flush())
            };
        }
    }
}

/// Prints the output until the container exits, once: a restart policy's next run is not
/// followed. Returns the status it exited with.
fn attach_output(name: &str, proxy: bool, mut attached: Attached) -> i32 {
    catch_ctrl_c();
    loop {
        let pid = c::running(name);
        // Where this run ended, and with what, if the policy started another.
        let ended = pid
            .and_then(|p| status::get(p, "run_end"))
            .filter(|v| Some(v) != attached.ran.as_ref())
            .and_then(|v| {
                let mut words = v.split(' ').skip(1);
                Some((
                    words.next()?.parse::<u64>().ok()?,
                    words.next()?.parse::<i32>().ok()?,
                ))
            });
        attached.print(ended.map_or(u64::MAX, |(end, _)| end));
        if let Some((_, code)) = ended {
            return code;
        }
        if pid.is_none() {
            // With `--rm` its record is gone too.
            let recorded = c::read(name).get("exit").and_then(|e| e.parse().ok());
            return recorded.unwrap_or(137);
        }
        if proxy
            && interrupted()
            && let Some(pid) = pid
        {
            INTERRUPTED.store(false, SeqCst);
            status::signal_id(pid, 2);
        }
        if !proxy && interrupted() {
            return 130;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stop_one(n: &str, grace: Option<u64>, signal: Option<u32>) {
    if let Some(pid) = c::running(n) {
        if let Some(g) = grace {
            status::set(pid, "stop_grace", &g.to_string());
        }
        if let Some(s) = signal {
            status::set(pid, "stop_signal", &s.to_string());
        }
        status::stop_id(pid);
    }
}

/// The container an argument list talks about: the first positional argument, or the one written
/// `name:path` (`cp`). Words of the command that runs inside are never taken for a name.
pub fn container_in(args: &[String]) -> Option<String> {
    const WITH_VALUE: [&str; 8] = [
        "-e",
        "--env",
        "-w",
        "--workdir",
        "-u",
        "--user",
        "--env-file",
        "-o",
    ];
    let mut it = args.iter();
    let mut first = None;
    while let Some(a) = it.next() {
        if WITH_VALUE.contains(&a.as_str()) {
            it.next();
        } else if !a.starts_with('-') {
            first = Some(a);
            break;
        }
    }
    let named = |t: &str| {
        let n = t.split_once(':').map_or(t, |(n, _)| n);
        (!n.is_empty() && !n.contains(['/', '\\']))
            .then(|| c::resolve(n))
            .flatten()
    };
    first.and_then(|a| named(a)).or_else(|| {
        args.iter()
            .filter(|a| !a.starts_with('-') && a.contains(':'))
            .find_map(|a| named(a))
    })
}

/// An event of the container (`attach`, `top`, `copy`, `export`, `exec_*`...), as Docker emits.
pub fn announce(name: Option<&str>, action: &str) {
    announce_with(name, action, &[]);
}

pub fn announce_with(name: Option<&str>, action: &str, extra: &[(&str, &str)]) {
    if let Some(n) = name {
        crate::resources::container_event_with(n, action, extra);
    }
}

/// Runs a command and, if it ended well, emits its event on the container it touched.
pub fn with_event(action: &str, args: &[String], f: fn(&[String]) -> i32) -> i32 {
    let c = container_in(args);
    let code = f(args);
    if code == 0 {
        announce(c.as_deref(), action);
    }
    code
}

/// `stop` of one container, without the name that the command prints.
pub fn stop_quietly(name: &str, grace: Option<u64>) {
    if let Some(r) = c::resolve(name) {
        stop_one(&r, grace, None);
        crate::resources::container_event(&r, "stop");
    }
}

pub fn stop(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &["-t", "--time", "-s", "--signal"]);
    if let Err(e) = unknown(&flags, &["-t", "--time", "-s", "--signal"]) {
        return fail(e);
    }
    let grace = val(&flags, &["-t", "--time"]).and_then(|v| v.parse().ok());
    let signal =
        val(&flags, &["-s", "--signal"]).and_then(|v| crate::compose::signal_number(v).ok());
    each(&names, |n| match c::resolve(n) {
        Some(r) => {
            stop_one(&r, grace, signal);
            crate::resources::container_event(&r, "stop");
            Ok(())
        }
        // A running container without a record: the registry knows it by pid or name.
        None => status::resolve(n)
            .map(|pid| {
                status::stop_id(pid);
            })
            .ok_or_else(|| no_container(n)),
    })
}

pub fn kill(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &["-s", "--signal"]);
    if let Err(e) = unknown(&flags, &["-s", "--signal"]) {
        return fail(e);
    }
    let signal = match val(&flags, &["-s", "--signal"]) {
        Some(s) => match crate::compose::signal_number(s) {
            Ok(n) => n,
            Err(e) => return fail(e),
        },
        None => 9,
    };
    each(&names, |n| {
        let pid = match c::resolve(n) {
            Some(r) => c::running(&r).ok_or(format!("container {r} is not running")),
            None => status::resolve(n).ok_or(format!("No such container: {n}")),
        }
        .map_err(|e| daemon(format!("cannot kill container: {n}: {e}")))?;
        status::signal_id(pid, signal);
        if let Some(r) = c::resolve(n) {
            announce_with(Some(&r), "kill", &[("signal", &signal.to_string())]);
        }
        Ok(())
    })
}

pub fn restart(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &["-t", "--time", "-s", "--signal"]);
    if let Err(e) = unknown(&flags, &["-t", "--time", "-s", "--signal"]) {
        return fail(e);
    }
    let grace = val(&flags, &["-t", "--time"]).and_then(|v| v.parse().ok());
    let signal =
        val(&flags, &["-s", "--signal"]).and_then(|v| crate::compose::signal_number(v).ok());
    each(&names, |n| {
        let r = target(n)?;
        if let Some(id) = c::running(&r) {
            status::restarting(id);
        }
        stop_one(&r, grace, signal);
        c::start(&r, true)?;
        crate::resources::container_event(&r, "restart");
        Ok(())
    })
}

/// What the daemon says to `rm` of a container that runs in `pid`.
pub fn removal_refused(name: &str, pid: u32) -> String {
    let what = match status::paused(pid) {
        true => "is paused and must be unpaused first",
        false => "is running: stop the container before removing or force remove",
    };
    format!("cannot remove container \"/{name}\": container {what}")
}

pub fn rm(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &[]);
    if let Err(e) = unknown(
        &flags,
        &["-f", "--force", "-v", "--volumes", "-l", "--link"],
    ) {
        return fail(e);
    }
    let force = has(&flags, &["-f", "--force"]);
    let mut code = 0;
    for n in &names {
        let r = match c::resolve(n) {
            Some(r) => r,
            None if force => continue,
            None => {
                code = fail(no_container(n));
                continue;
            }
        };
        if let Some(pid) = c::running(&r) {
            if !force {
                code = fail(daemon(removal_refused(&r, pid)));
                continue;
            }
            stop_one(&r, Some(0), None);
        }
        if has(&flags, &["-v", "--volumes"]) {
            c::remove(&r);
        } else {
            c::remove_keeping_volumes(&r);
        }
        println!("{n}");
    }
    code
}

pub fn wait(args: &[String]) -> i32 {
    let mut code = 0;
    for n in args {
        match target(n) {
            Ok(r) => {
                while c::running(&r).is_some() {
                    std::thread::sleep(Duration::from_millis(100));
                }
                println!(
                    "{}",
                    c::read(&r)
                        .get("exit")
                        .cloned()
                        .unwrap_or_else(|| "0".into())
                );
            }
            Err(e) => code = fail(e),
        }
    }
    code
}

fn not_running(name: &str) -> String {
    daemon(format!("container {name} is not running"))
}

pub fn pause(args: &[String], on: bool) -> i32 {
    each(args, |n| {
        let r = target(n)?;
        let pid = c::running(&r).ok_or_else(|| not_running(&r))?;
        if on {
            if status::get(pid, "paused").is_some() {
                return Err(daemon(format!("Container {r} is already paused")));
            }
            // Said first: nothing is to be started in it from here on.
            status::set(pid, "paused", "-");
            let suspended: Vec<String> = (crate::procs::freeze_tree(pid).iter())
                .map(u32::to_string)
                .collect();
            if !suspended.is_empty() {
                status::set(pid, "paused", &suspended.join(","));
            }
        } else if !status::unpause(pid) {
            return Err(daemon(format!("Container {r} is not paused")));
        }
        crate::resources::container_event(&r, if on { "pause" } else { "unpause" });
        Ok(())
    })
}

pub fn rename(args: &[String]) -> i32 {
    let [old, new] = args else {
        return fail("usage: elfo rename <container> <new name>");
    };
    let r = match target(old) {
        Ok(r) => r,
        Err(e) => return fail(e),
    };
    let running = c::running(&r);
    if let Err(e) = c::rename(&r, new) {
        return fail(daemon(e));
    }
    // A running container goes by the name in the registry, which others look it up in.
    if let Some(pid) = running {
        status::set(pid, "name", new);
        crate::resources::publish_hosts();
    }
    crate::resources::container_event(new, "rename");
    0
}

/// `update`: restart policy and limits of a container made by `run`/`create`, applied at the next start.
pub fn update(args: &[String]) -> i32 {
    let (flags, names) = split_flags(
        args,
        &[
            "--restart",
            "-m",
            "--memory",
            "--pids-limit",
            "--cpus",
            "--cpu-shares",
            "-c",
            "--memory-swap",
            "--memory-reservation",
            "--kernel-memory",
            "--blkio-weight",
            "--cpu-period",
            "--cpu-quota",
            "--cpu-rt-period",
            "--cpu-rt-runtime",
            "--cpuset-cpus",
            "--cpuset-mems",
        ],
    );
    each(&names, |n| {
        let r = target(n)?;
        let file = PathBuf::from(c::spec(&r).get("file").cloned().unwrap_or_default());
        let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
        let mut doc: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("container {r}: {e}"))?;
        // `app` for a container of `run`, the service's name for one of Compose.
        let svc = doc["services"]
            .as_object_mut()
            .and_then(|m| m.values_mut().next())
            .ok_or_else(|| format!("container {r}: no service in its file"))?;
        for (k, v) in &flags {
            let Some(v) = v else { continue };
            let key = match k.as_str() {
                "--restart" => "restart",
                "-m" | "--memory" => "mem_limit",
                "--pids-limit" => "pids_limit",
                "--cpus" => "cpus",
                "-c" | "--cpu-shares" => "cpu_shares",
                "--memory-swap" => "memswap_limit",
                "--memory-reservation" => "mem_reservation",
                "--kernel-memory" => "kernel_memory",
                "--cpu-period" => "cpu_period",
                "--cpu-quota" => "cpu_quota",
                "--cpu-rt-period" => "cpu_rt_period",
                "--cpu-rt-runtime" => "cpu_rt_runtime",
                "--cpuset-cpus" => "cpuset",
                "--cpuset-mems" => "cpuset_mems",
                "--blkio-weight" => {
                    svc["blkio_config"]["weight"] = json!(v);
                    continue;
                }
                _ => continue,
            };
            svc[key] = json!(v);
        }
        // The new file must be a valid container, with the errors Docker gives for the limits.
        let new_text = serde_json::to_string_pretty(&doc).unwrap_or_default();
        let manifest = crate::compose::parse(&new_text)?;
        std::fs::write(&file, new_text).map_err(|e| e.to_string())?;
        if let Some(pid) = c::running(&r) {
            apply_live(pid, &manifest)?;
        }
        crate::resources::container_event(&r, "update");
        Ok(())
    })
}

/// A running container takes the new limits at once: the Job Object, and the table the
/// guest reads (/proc, /sys/fs/cgroup, getrlimit) through a file in its control folder.
fn apply_live(pid: u32, m: &crate::compose::Manifest) -> Result<(), String> {
    let memory = crate::sandbox::memory_of(m.memory, m.limits.num("memswap"));
    let l = crate::sandbox::JobLimits {
        memory: memory.filter(|b| *b > 0).map(|b| b as usize),
        processes: m.processes.unwrap_or(256),
        cpuset: (m.cpuset).and_then(|c| crate::cpusets::usable(c as usize)),
        rate: m.cpu_rate,
        weight: m.cpu_weight,
    };
    // A container started in Job mode, or by an older loader, may have no named Job.
    let _ = crate::sandbox::update_job(pid, &l);
    if let Some(dir) = status::get(pid, "ctl_dir") {
        let p = PathBuf::from(dir).join(format!("elfo-limits-{pid}"));
        std::fs::write(p, crate::limits::encode(&m.limits.kv)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ---- ps / inspect / logs -------------------------------------------------------------------

struct Row {
    id: String,
    name: String,
    image: String,
    command: String,
    created: u64,
    status: String,
    ports: String,
    state: &'static str,
    labels: Vec<(String, String)>,
}

fn rows() -> Vec<Row> {
    let mut v = Vec::new();
    let mut seen = BTreeSet::new();
    // First the records of containers that were killed are settled: a `--rm` one is not listed.
    status::list();
    for n in c::names() {
        // Looked for before the record is read: finding a run that was killed records its end,
        // and removes a `--rm` one.
        let pid = c::running(&n);
        let st = c::read(&n);
        // Being removed as it was listed.
        if st.is_empty() {
            continue;
        }
        let reg = pid.map(status::all_fields).unwrap_or_default();
        let state = if pid.is_some() {
            if reg.contains_key("paused") {
                "paused"
            } else {
                "running"
            }
        } else if c::exited(&st) {
            "exited"
        } else {
            "created"
        };
        if let Some(p) = pid {
            seen.insert(p);
        }
        v.push(Row {
            id: st.get("id").cloned().unwrap_or_default(),
            name: n.clone(),
            image: st.get("image").cloned().unwrap_or_default(),
            command: st.get("command").cloned().unwrap_or_default(),
            created: st.get("created").and_then(|x| x.parse().ok()).unwrap_or(0),
            status: c::status_text(&n),
            ports: ports_text(&reg),
            state,
            labels: labels_or_file(&reg, &n),
        });
    }
    // Running containers that have no record (`run -f file`).
    for (pid, f) in status::list() {
        if seen.contains(&pid) || f.get("name").is_some_and(|n| c::exists(n)) {
            continue;
        }
        v.push(Row {
            id: pid.to_string(),
            name: f.get("name").cloned().unwrap_or_default(),
            image: f.get("image").cloned().unwrap_or_default(),
            command: String::new(),
            created: f.get("started").and_then(|x| x.parse().ok()).unwrap_or(0),
            status: format!(
                "Up {}{}",
                f.get("started")
                    .and_then(|s| s.parse().ok())
                    .map_or_else(String::new, status::since),
                f.get("health")
                    .map_or_else(String::new, |h| format!(" ({h})"))
            ),
            ports: ports_text(&f),
            state: "running",
            labels: labels_of(&f),
        });
    }
    v
}

fn labels_of(f: &status::Fields) -> Vec<(String, String)> {
    f.iter()
        .filter_map(|(k, v)| k.strip_prefix("label.").map(|k| (k.to_string(), v.clone())))
        .collect()
}

pub fn ports_text(f: &status::Fields) -> String {
    f.get("ports")
        .map(|p| {
            crate::ports::from_field(p)
                .iter()
                .map(|p| format!("{}:{}->{}/{}", p.shown_ip(), p.host, p.guest, p.proto()))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

pub fn ps(args: &[String]) -> i32 {
    let (flags, _) = split_flags(args, &["--format", "-f", "--filter", "-n", "--last"]);
    if let Err(e) = unknown(
        &flags,
        &[
            "-a",
            "--all",
            "-q",
            "--quiet",
            "--no-trunc",
            "--format",
            "-s",
            "--size",
            "-f",
            "--filter",
            "-n",
            "--last",
            "-l",
            "--latest",
        ],
    ) {
        return fail(e);
    }
    let all = has(&flags, &["-a", "--all"]);
    let quiet = has(&flags, &["-q", "--quiet"]);
    let trunc = !has(&flags, &["--no-trunc"]);
    let format = val(&flags, &["--format"]);
    let mut list: Vec<Row> = rows();
    let mut by_status = false;
    for (k, v) in &flags {
        if matches!(k.as_str(), "-f" | "--filter") {
            let Some(v) = v else { continue };
            let (key, want) = v.split_once('=').unwrap_or((v, ""));
            by_status |= key == "status";
            list.retain(|r| match key {
                "name" => r.name.contains(want),
                "id" => r.id.starts_with(want),
                "status" => r.state == want,
                "ancestor" | "image" => r.image == want || r.image.starts_with(&format!("{want}:")),
                "label" => match want.split_once('=') {
                    Some((lk, lv)) => r.labels.iter().any(|(k, v)| k == lk && v == lv),
                    None => r.labels.iter().any(|(k, _)| k == want),
                },
                "health" => r.status.contains(&format!("({want})")),
                "exited" => r.status.starts_with(&format!("Exited ({want})")),
                _ => true,
            });
        }
    }
    if !all && !by_status {
        list.retain(|r| r.state == "running" || r.state == "paused");
    }
    list.sort_by_key(|r| std::cmp::Reverse(r.created));
    if has(&flags, &["-l", "--latest"]) {
        list.truncate(1);
    }
    if let Some(n) = val(&flags, &["-n", "--last"])
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|n| *n > 0)
    {
        list.truncate(n);
    }
    let short = |r: &Row| -> String {
        if trunc {
            r.id.chars().take(12).collect()
        } else {
            r.id.clone()
        }
    };
    if quiet {
        list.iter().for_each(|r| println!("{}", short(r)));
        return 0;
    }
    if let Some(f) = format {
        let (table, f) = match f.strip_prefix("table ") {
            Some(t) => (true, t.to_string()),
            None => (false, f.to_string()),
        };
        if f == "json" {
            for r in &list {
                println!("{}", row_json(r));
            }
            return 0;
        }
        if table {
            println!("{}", render_template(&f, None));
        }
        for r in &list {
            println!("{}", render_template(&f, Some(r)));
        }
        return 0;
    }
    println!(
        "{:<13} {:<24} {:<22} {:<16} {:<24} {:<28} NAMES",
        "CONTAINER ID", "IMAGE", "COMMAND", "CREATED", "STATUS", "PORTS"
    );
    for r in &list {
        println!(
            "{:<13} {:<24} {:<22} {:<16} {:<24} {:<28} {}",
            short(r),
            r.image,
            if r.command.is_empty() {
                String::new()
            } else {
                quoted(&r.command, trunc)
            },
            format!("{} ago", status::since(r.created)),
            r.status,
            r.ports,
            r.name
        );
    }
    0
}

/// The command between quotes, cut at 20 characters as `docker ps` does.
fn quoted(command: &str, trunc: bool) -> String {
    if trunc && command.chars().count() > 20 {
        let start: String = command.chars().take(19).collect();
        format!("\"{start}…\"")
    } else {
        format!("\"{command}\"")
    }
}

fn row_json(r: &Row) -> String {
    json!({"ID": r.id, "Names": r.name, "Image": r.image, "Command": r.command,
        "CreatedAt": r.created, "Status": r.status, "State": r.state, "Ports": r.ports,
        "Labels": r.labels.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",")})
    .to_string()
}

/// Go-template subset: `{{.Field}}`; with `None`, the column names.
fn render_template(t: &str, r: Option<&Row>) -> String {
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find("}}") else { break };
        let field = rest[i + 2..i + j].trim().trim_start_matches('.');
        out.push_str(&match (r, field) {
            (None, f) => f.to_uppercase(),
            (Some(r), "ID") => r.id.chars().take(12).collect(),
            (Some(r), "Names") => r.name.clone(),
            (Some(r), "Image") => r.image.clone(),
            (Some(r), "Command") => r.command.clone(),
            (Some(r), "Status") => r.status.clone(),
            (Some(r), "State") => r.state.to_string(),
            (Some(r), "Ports") => r.ports.clone(),
            (Some(r), "CreatedAt") => r.created.to_string(),
            (Some(r), "RunningFor") => format!("{} ago", status::since(r.created)),
            (Some(r), "Labels") => r
                .labels
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(","),
            (Some(r), "json") | (Some(r), "json .") => row_json(r),
            _ => String::new(),
        });
        rest = &rest[i + j + 2..];
    }
    out.push_str(rest);
    out.replace("\\t", "\t")
}

pub fn iso8601(t: u64) -> String {
    let (days, secs) = ((t / 86400) as i64, t % 86400);
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// An RFC 3339 time with nanoseconds, from nanoseconds since 1970.
pub fn rfc3339_nanos(nanos: u64) -> String {
    let whole = iso8601(nanos / 1_000_000_000);
    format!(
        "{}.{:09}Z",
        whole.trim_end_matches('Z'),
        nanos % 1_000_000_000
    )
}

/// The service a container runs, as written in its file (`null` without one).
pub fn service_doc(name: &str) -> serde_json::Value {
    let spec = c::spec(name);
    let Some(text) = spec
        .get("file")
        .and_then(|f| std::fs::read_to_string(f).ok())
    else {
        return serde_json::Value::Null;
    };
    // The file escapes `$` so that it is not interpolated.
    let doc: serde_json::Value = serde_json::from_str(&text.replace("$$", "$")).unwrap_or_default();
    let services = &doc["services"];
    match spec.get("service").filter(|s| !s.is_empty()) {
        Some(s) => services[s.as_str()].clone(),
        None => services
            .as_object()
            .and_then(|m| m.values().next())
            .cloned()
            .unwrap_or_default(),
    }
}

/// A Compose mapping written as a map or as a list of `KEY=VALUE`.
pub fn pairs(v: &serde_json::Value) -> Vec<(String, String)> {
    let text = |v: &serde_json::Value| match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        v => v.to_string(),
    };
    match v {
        serde_json::Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), text(v))).collect(),
        serde_json::Value::Array(l) => l
            .iter()
            .filter_map(|x| x.as_str())
            .map(|x| {
                let (k, v) = x.split_once('=').unwrap_or((x, ""));
                (k.to_string(), v.to_string())
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A stopped container keeps the labels of its file.
fn labels_or_file(f: &status::Fields, name: &str) -> Vec<(String, String)> {
    let labels = labels_of(f);
    if labels.is_empty() {
        pairs(&service_doc(name)["labels"])
    } else {
        labels
    }
}

/// Docker-shaped JSON for `inspect`.
/// `HostConfig.LogConfig` of `inspect`.
fn log_config(name: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(c::dir(name).join("compose.json")).unwrap_or_default();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let logging = &doc["services"]["app"]["logging"];
    let driver = logging["driver"].as_str().unwrap_or("json-file");
    let options = logging["options"].as_object().cloned().unwrap_or_default();
    serde_json::json!({"Type": driver, "Config": options})
}

pub fn inspect_json(name: &str) -> Option<serde_json::Value> {
    let rec = c::resolve(name);
    // Looked for before the record is read: finding a run that was killed records its end.
    let pid = rec
        .as_deref()
        .and_then(c::running)
        .or_else(|| status::resolve(name));
    let (cname, st) = match &rec {
        Some(n) => (n.clone(), c::read(n)),
        None => {
            let f = status::all_fields(pid?);
            (
                f.get("name").cloned().unwrap_or_default(),
                status::Fields::new(),
            )
        }
    };
    let reg = pid.map(status::all_fields).unwrap_or_default();
    let running = pid.is_some();
    let ts = |k: &str, f: &status::Fields| {
        f.get(k)
            .and_then(|s| s.parse::<u64>().ok())
            .map_or_else(|| "0001-01-01T00:00:00Z".to_string(), iso8601)
    };
    let spec = rec.as_deref().map(c::spec).unwrap_or_default();
    let labels: serde_json::Map<String, serde_json::Value> = labels_or_file(&reg, &cname)
        .into_iter()
        .map(|(k, v)| (k, json!(v)))
        .collect();
    let status_word = if running {
        if reg.contains_key("paused") {
            "paused"
        } else {
            "running"
        }
    } else if c::exited(&st) {
        "exited"
    } else {
        "created"
    };
    let mut state = json!({
        "Status": status_word,
        "Running": running,
        "Paused": reg.contains_key("paused"),
        "Pid": pid.map_or(0, status::pid_of_first),
        "ExitCode": st.get("exit").and_then(|e| e.parse::<i64>().ok()).unwrap_or(0),
        "StartedAt": if running {
            ts("started", &reg)
        } else if st.contains_key("failed") {
            // It never started: no times, as Docker shows it.
            ts("", &st)
        } else {
            ts("started", &st)
        },
        "FinishedAt": ts(if c::exited(&st) { "finished" } else { "" }, &st),
        "OOMKilled": st.contains_key("oom"),
    });
    if let Some(h) = reg.get("health") {
        state["Health"] = json!({
            "Status": h,
            "FailingStreak": reg.get("failing_streak").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0),
            "Log": reg.get("health_log").and_then(|l| serde_json::from_str::<serde_json::Value>(l).ok()).unwrap_or_else(|| json!([])),
        });
    }
    let image = st
        .get("image")
        .or_else(|| reg.get("image"))
        .cloned()
        .unwrap_or_default();
    let mut bindings = serde_json::Map::new();
    for p in crate::ports::from_field(reg.get("ports").map(String::as_str).unwrap_or("")) {
        let entry = json!({"HostIp": p.shown_ip(), "HostPort": p.host.to_string()});
        let slot = bindings
            .entry(format!("{}/{}", p.guest, p.proto()))
            .or_insert_with(|| json!([]));
        if let Some(a) = slot.as_array_mut() {
            a.push(entry);
        }
    }
    let mut host = json!({
        "NetworkMode": crate::netns::mode_of(&cname),
        "RestartPolicy": {"Name": reg.get("restart").cloned().unwrap_or_else(|| "no".into())},
        "AutoRemove": spec.get("rm").is_some_and(|r| r == "1"),
        "PortBindings": bindings,
        "LogConfig": log_config(name),
    });
    if let (Some(h), Some(r)) = (
        host.as_object_mut(),
        resources_json(spec.get("file").map(String::as_str)).as_object(),
    ) {
        h.extend(r.clone());
    }
    let mut config = json!({
        "Image": image,
        "Labels": labels,
        "Hostname": hostname_of(&spec, st.get("id")),
    });
    if let Some(h) = healthcheck_of(&spec, &image) {
        config["Healthcheck"] = h;
    }
    Some(json!({
        "Id": st.get("id").cloned().unwrap_or_else(|| pid.map(|p| p.to_string()).unwrap_or_default()),
        "Created": ts("created", &st),
        "Name": format!("/{cname}"),
        "State": state,
        "Image": image,
        "LogPath": c::log_path(&cname).to_string_lossy(),
        "RestartCount": st.get("restarts").and_then(|n| n.parse::<u32>().ok()).unwrap_or(0),
        "HostConfig": host,
        "Config": config,
        "NetworkSettings": network_settings(&cname, &spec),
    }))
}

/// `Config.Healthcheck`: what the container's file sets (`--health-*`, `--no-healthcheck`) over
/// the image's, as Docker merges them.
fn healthcheck_of(
    spec: &std::collections::BTreeMap<String, String>,
    image: &str,
) -> Option<serde_json::Value> {
    let m = spec
        .get("file")
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| crate::compose::parse(&t).ok());
    let mut own = m
        .as_ref()
        .and_then(|m| m.health.clone().or_else(|| m.health_tune.clone()));
    if m.is_some_and(|m| m.health_off) {
        let mut off = crate::health::Health::new(Vec::new());
        off.off = true;
        own = Some(off);
    }
    let base = crate::images::config(image).ok().and_then(|c| c.health);
    match (own, base) {
        (Some(mut h), Some(base)) => {
            h.inherit(&base);
            Some(h.json())
        }
        (own, base) => own.or(base).map(|h| h.json()),
    }
}

/// The `hostname` of the container's file, or its id, as Docker names it.
fn hostname_of(spec: &std::collections::BTreeMap<String, String>, id: Option<&String>) -> String {
    spec.get("file")
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| crate::compose::parse(&t).ok())
        .map(|m| m.hostname)
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| id.cloned().unwrap_or_default())
}

/// The addresses of a running container on its networks; the top-level ones are those of
/// its first network.
fn network_settings(
    name: &str,
    spec: &std::collections::BTreeMap<String, String>,
) -> serde_json::Value {
    let m = spec
        .get("file")
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| crate::compose::parse(&t).ok());
    let running = c::running(name).is_some();
    let nics = if running {
        crate::endpoints::nics(name)
    } else {
        Vec::new()
    };
    let mut networks = serde_json::Map::new();
    let mut first = None;
    for (i, (net, aliases)) in crate::resources::container_networks(name)
        .into_iter()
        .enumerate()
    {
        let nic = nics.get(i);
        let text = |x: Option<String>| x.unwrap_or_default();
        let entry = json!({
            "Aliases": aliases,
            "IPAddress": text(nic.and_then(|n| n.v4).map(|c| c.addr.to_string())),
            "IPPrefixLen": nic.and_then(|n| n.v4).map_or(0, |c| c.prefix),
            "Gateway": text(nic.and_then(|n| n.gw4).map(|g| g.to_string())),
            "GlobalIPv6Address": text(nic.and_then(|n| n.v6).map(|c| c.addr.to_string())),
            "GlobalIPv6PrefixLen": nic.and_then(|n| n.v6).map_or(0, |c| c.prefix),
            "IPv6Gateway": text(nic.and_then(|n| n.gw6).map(|g| g.to_string())),
            "MacAddress": text(nic.map(|n| n.mac.map(|b| format!("{b:02x}")).join(":"))),
        });
        first.get_or_insert_with(|| entry.clone());
        networks.insert(net, entry);
    }
    let mut out = first.unwrap_or_else(|| {
        json!({
            "IPAddress": "", "IPPrefixLen": 0, "Gateway": "", "MacAddress": "",
            "GlobalIPv6Address": "",
        })
    });
    if let Some(entry) = out.as_object_mut() {
        entry.remove("Aliases");
    }
    out["Ports"] = json!({});
    out["LinkLocalIPv4Addresses"] = json!(m.map(|m| m.link_local).unwrap_or_default());
    out["Networks"] = serde_json::Value::Object(networks);
    out
}

/// `HostConfig` resource fields (what `docker inspect` shows), from the container's manifest.
fn resources_json(file: Option<&str>) -> serde_json::Value {
    let Some(m) = file
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| crate::compose::parse(&t).ok())
    else {
        return json!({});
    };
    let l = &m.limits;
    let n = |k: &str| l.num(k).unwrap_or(0);
    let devices = |k: &str, rate: &str| -> Vec<serde_json::Value> {
        l.list(k)
            .iter()
            .filter_map(|d| d.rsplit_once(':'))
            .map(|(p, r)| json!({"Path": p, rate: r.parse::<u64>().unwrap_or(0)}))
            .collect()
    };
    let ulimits: Vec<serde_json::Value> = l
        .list("ulimits")
        .iter()
        .filter_map(|u| {
            let (name, v) = u.split_once('=')?;
            let (_, soft, hard) = crate::limits::parse_ulimit(name, v).ok()?;
            let num = |x: u64| if x == u64::MAX { json!(-1) } else { json!(x) };
            Some(json!({"Name": name, "Soft": num(soft), "Hard": num(hard)}))
        })
        .collect();
    let cpus = crate::compose::cpu_numbers(&m);
    let host_devices: Vec<serde_json::Value> = l
        .list("host_devices")
        .iter()
        .filter_map(|d| {
            let mut p = d.split('|');
            Some(json!({
                "PathOnHost": p.next()?,
                "PathInContainer": p.next()?,
                "CgroupPermissions": p.next()?,
            }))
        })
        .collect();
    let mut requests = Vec::new();
    if l.get("gpu_request").is_some() {
        requests.push(json!({"Driver": "", "Count": -1, "DeviceIDs": null,
            "Capabilities": [["gpu"]], "Options": {}}));
    }
    let cdi = l.list("cdi_devices");
    if !cdi.is_empty() {
        requests.push(json!({"Driver": "cdi", "Count": 0, "DeviceIDs": cdi,
            "Capabilities": null, "Options": null}));
    }
    let mut out = json!({
        "Memory": m.memory.unwrap_or(0),
        "MemorySwap": l.num("memswap").unwrap_or(if m.memory.is_some() { 2 * m.memory.unwrap_or(0) as i64 } else { 0 }),
        "MemoryReservation": n("reservation"),
        "MemorySwappiness": l.num("swappiness"),
        "KernelMemory": 0,
        "OomKillDisable": l.get("oom_kill_disable") == Some("true"),
        "OomScoreAdj": n("oom_score_adj"),
        "PidsLimit": m.processes.map_or(json!(null), |p| json!(p)),
        "NanoCpus": cpus.0,
        "CpuShares": n("cpu_shares"),
        "CpuPeriod": cpus.1,
        "CpuQuota": cpus.2,
        "CpusetCpus": m.cpuset.map(crate::compose::mask_text).unwrap_or_default(),
        "CpusetMems": l.get("cpuset_mems").unwrap_or(""),
        // Discarded, as on a cgroup v2 host.
        "CpuRealtimePeriod": 0,
        "CpuRealtimeRuntime": 0,
        "ShmSize": l.num("shm").unwrap_or(64 << 20),
        "Ulimits": ulimits,
        "BlkioWeight": n("blkio_weight"),
        "BlkioWeightDevice": devices("blkio_weight_device", "Weight"),
        "BlkioDeviceReadBps": devices("read_bps", "Rate"),
        "BlkioDeviceWriteBps": devices("write_bps", "Rate"),
        "BlkioDeviceReadIOps": devices("read_iops", "Rate"),
        "BlkioDeviceWriteIOps": devices("write_iops", "Rate"),
        "IOMaximumBandwidth": n("io_max_bandwidth_all"),
        "IOMaximumIOps": n("io_max_iops_all"),
        "Privileged": l.get("privileged") == Some("1"),
        "CapAdd": l.list("cap_add"),
        "CapDrop": l.list("cap_drop"),
        "GroupAdd": l.list("group_add"),
        "SecurityOpt": l.list("security_opt"),
        "Sysctls": l.list("sysctls").iter().filter_map(|s| s.split_once('='))
            .map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(),
    });
    let more = json!({
        "IpcMode": l.get("ipc").unwrap_or("private"),
        "PidMode": l.get("pid").unwrap_or(""),
        "UTSMode": l.get("uts").unwrap_or(""),
        "UsernsMode": l.get("userns_mode").unwrap_or(""),
        "CgroupnsMode": l.get("cgroup").unwrap_or("private"),
        "CgroupParent": l.get("cgroup_parent").unwrap_or(""),
        "Runtime": l.get("runtime").unwrap_or("runc"),
        "Isolation": l.get("isolation").unwrap_or(""),
        "DeviceCgroupRules": l.list("device_rules"),
        "Devices": host_devices,
        "DeviceRequests": if requests.is_empty() { json!(null) } else { json!(requests) },
        "Annotations": l.list("annotations").iter().filter_map(|s| s.split_once('='))
            .map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(),
    });
    if let (Some(o), Some(m)) = (out.as_object_mut(), more.as_object()) {
        o.extend(m.clone());
    }
    out
}

pub fn inspect(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &["-f", "--format", "--type"]);
    let format = val(&flags, &["-f", "--format"]);
    let mut out = Vec::new();
    let mut code = 0;
    let kind = val(&flags, &["--type"]).unwrap_or("");
    for n in &names {
        let found = match kind {
            "image" => crate::images::inspect_json(n).ok(),
            "container" => inspect_json(n),
            _ => inspect_json(n).or_else(|| crate::images::inspect_json(n).ok()),
        };
        match found {
            Some(j) => out.push(j),
            None => code = client_fail(format!("Error: No such object: {n}")),
        }
    }
    match format {
        Some(f) => out
            .iter()
            .for_each(|j| println!("{}", template_value(f, j))),
        None => println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default()),
    }
    code
}

/// `--format` over one JSON value, with the Go template subset.
pub fn template_value(t: &str, v: &serde_json::Value) -> String {
    crate::template::render(t, v).unwrap_or_else(|e| e.to_string())
}

/// The `--since`/`--until` window of `logs`, in seconds since 1970.
#[derive(Clone, Copy, Default)]
pub struct Window {
    since: Option<f64>,
    until: Option<f64>,
}

impl Window {
    pub fn parse(since: Option<&str>, until: Option<&str>) -> Result<Window, String> {
        let at = |v: Option<&str>| match v {
            None => Ok(None),
            Some(s) => crate::resources::when(s)
                .map(Some)
                .ok_or_else(|| format!("failed to parse {s} as time")),
        };
        Ok(Window {
            since: at(since)?,
            until: at(until)?,
        })
    }

    /// The text of a line of the log, with its time if asked; `None` if it is outside.
    pub fn line(&self, at: Option<u64>, text: &str, stamps: bool) -> Option<String> {
        let at = at.unwrap_or_else(|| c::now() * 1_000_000_000);
        let secs = at as f64 / 1e9;
        if self.since.is_some_and(|s| secs < s) || self.until.is_some_and(|u| secs > u) {
            return None;
        }
        if !stamps {
            return Some(text.to_string());
        }
        let whole = iso8601(at / 1_000_000_000);
        let whole = whole.trim_end_matches('Z');
        Some(format!("{whole}.{:09}Z {text}", at % 1_000_000_000))
    }
}

pub fn print_log(name: &str, offset: &mut u64, stamps: bool, window: Window) {
    let (mut o, mut e) = (std::io::stdout().lock(), std::io::stderr().lock());
    for l in c::log_after(name, offset) {
        let Some(line) = window.line(l.at, &l.text, stamps) else {
            continue;
        };
        let _ = if l.stderr {
            // In the order in which they were written, where both are seen together.
            o.flush().and_then(|()| writeln!(e, "{line}"))
        } else {
            writeln!(o, "{line}")
        };
    }
    let _ = o.flush();
}

pub fn logs(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &["--tail", "-n", "--since", "--until"]);
    if let Err(e) = unknown(
        &flags,
        &[
            "-f",
            "--follow",
            "--tail",
            "-n",
            "-t",
            "--timestamps",
            "--since",
            "--until",
            "--details",
        ],
    ) {
        return fail(e);
    }
    let [n] = names.as_slice() else {
        return fail("usage: elfo logs [-f] [--tail N] [-t] <container>");
    };
    let name = match target(n) {
        Ok(n) => n,
        Err(e) => return fail(e),
    };
    if c::unreadable(&c::read(&name)) {
        return fail(daemon("configured logging driver does not support reading"));
    }
    let stamps = has(&flags, &["-t", "--timestamps"]);
    let window = match Window::parse(val(&flags, &["--since"]), val(&flags, &["--until"])) {
        Ok(w) => w,
        Err(e) => return fail(e),
    };
    let mut off = 0u64;
    if let Some(t) = val(&flags, &["--tail", "-n"]).filter(|t| *t != "all") {
        let Ok(t) = t.parse::<usize>() else {
            return fail(format!("invalid --tail: {t}"));
        };
        off = c::log_tail(&name, t);
    }
    if !has(&flags, &["-f", "--follow"]) {
        print_log(&name, &mut off, stamps, window);
        return 0;
    }
    catch_ctrl_c();
    loop {
        print_log(&name, &mut off, stamps, window);
        if interrupted() || (c::running(&name).is_none() && !log_grew(&name, off)) {
            return 0;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn log_grew(name: &str, off: u64) -> bool {
    let (base, data) = c::log_contents(name);
    base + data.len() as u64 > off
}

pub fn port(args: &[String]) -> i32 {
    let Some(n) = args.first() else {
        return fail("usage: elfo port <container> [port]");
    };
    let Some(j) = inspect_json(n) else {
        return fail(no_container(n));
    };
    let want = args.get(1).cloned();
    let Some(map) = j["HostConfig"]["PortBindings"].as_object() else {
        return 0;
    };
    let mut found = false;
    for (k, v) in map {
        let (g, proto) = k.split_once('/').unwrap_or((k.as_str(), "tcp"));
        // `docker port c 53/udp` names the protocol; without one, tcp.
        let matches = want.as_deref().is_none_or(|w| {
            let (wg, wp) = w.split_once('/').unwrap_or((w, "tcp"));
            wg == g && wp == proto
        });
        if matches {
            found = true;
            for b in v.as_array().into_iter().flatten() {
                let host = b["HostPort"].as_str().unwrap_or("");
                let ip = b["HostIp"].as_str().unwrap_or("0.0.0.0");
                if want.is_some() {
                    println!("{ip}:{host}");
                } else {
                    println!("{k} -> {ip}:{host}");
                }
            }
        }
    }
    if !found && let Some(w) = want {
        let proto = if w.contains('/') { "" } else { "/tcp" };
        return client_fail(format!(
            "Error: No public port '{w}{proto}' published for {n}"
        ));
    }
    0
}

/// `docker top`: the processes of a running container under the options of `ps`, `-ef` unless
/// others are given.
pub fn processes(name: &str, options: &str) -> Result<crate::top::Table, String> {
    let options = if options.trim().is_empty() {
        "-ef"
    } else {
        options
    };
    crate::top::check(options)?;
    let pid = c::running(name).ok_or_else(|| not_running(name))?;
    let other = || {
        format!(
            "cannot tell the processes of {name}: {}",
            status::OTHER_VERSION
        )
    };
    // 0.2.4 and before do not answer it.
    if !status::answers(pid) {
        return Err(other());
    }
    let (code, out) = request(name, json!({"kind": "top"}), None)?;
    let facts: Option<serde_json::Value> = serde_json::from_slice(&out).ok().filter(|_| code == 0);
    let facts = facts.ok_or_else(|| match status::same_processes(pid) {
        true => format!("container {name} does not tell its processes"),
        false => other(),
    })?;
    crate::top::table(&facts, options)
}

pub fn top(args: &[String]) -> i32 {
    let Some((n, options)) = args.split_first() else {
        return fail("usage: elfo top <container> [ps options]");
    };
    match target(n).and_then(|r| processes(&r, &options.join(" "))) {
        Ok(table) => {
            print!("{}", table.text());
            0
        }
        Err(e) => fail(e),
    }
}

pub fn stats(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &["--format"]);
    if let Err(e) = unknown(
        &flags,
        &["-a", "--all", "--no-stream", "--no-trunc", "--format"],
    ) {
        return fail(e);
    }
    let once = has(&flags, &["--no-stream"]);
    let format = val(&flags, &["--format"]);
    let table = format.is_none_or(|f| f.starts_with("table"));
    catch_ctrl_c();
    let mut told = std::collections::BTreeSet::new();
    loop {
        if table && format.is_none() {
            println!(
                "{:<13} {:<20} {:<8} {:<22} {:<7} PIDS",
                "CONTAINER ID", "NAME", "CPU %", "MEM USAGE / LIMIT", "MEM %"
            );
        }
        let mut targets: Vec<(String, u32)> = Vec::new();
        if names.is_empty() {
            for r in rows().iter().filter(|r| r.state == "running") {
                if let Some(p) = c::running(&r.name).or_else(|| r.id.parse().ok()) {
                    targets.push((r.name.clone(), p));
                }
            }
        } else {
            for n in &names {
                match target(n).and_then(|r| {
                    let pid = c::running(&r).ok_or_else(|| not_running(&r))?;
                    Ok((r, pid))
                }) {
                    Ok(t) => targets.push(t),
                    Err(e) => say(e),
                }
            }
        }
        let t0: Vec<u64> = targets
            .iter()
            .map(|(_, p)| crate::procs::cpu_time(*p))
            .collect();
        for (n, p) in &targets {
            if !status::same_processes(*p) && told.insert(n.clone()) {
                eprintln!(
                    "[loader] cannot count the PIDS of {n}: {}",
                    status::OTHER_VERSION
                );
            }
        }
        let w = Instant::now();
        std::thread::sleep(Duration::from_millis(500));
        for (i, (n, p)) in targets.iter().enumerate() {
            let dt = crate::procs::cpu_time(*p).saturating_sub(t0[i]) as f64 / 1e7;
            let cpu = dt / w.elapsed().as_secs_f64() * 100.0;
            let procs = crate::procs::container(*p);
            // The same figure the container reads in `memory.current`.
            let used = crate::oom::used(&procs) as f64;
            let state = c::read(n);
            let limit = memory_limit(n) as f64;
            let id = state.get("id").cloned().unwrap_or_else(|| p.to_string());
            let cpu = format!("{cpu:.2}%");
            let usage = format!("{} / {}", binary_size(used), binary_size(limit));
            let percent = format!("{:.2}%", used / limit.max(1.0) * 100.0);
            // Threads, as Docker's PIDS column.
            let tasks = status::tasks(*p).map_or("--".to_string(), |n| n.to_string());
            match &format {
                None => println!("{id:<13} {n:<20} {cpu:<8} {usage:<22} {percent:<7} {tasks}"),
                Some(f) => {
                    let row = serde_json::json!({
                        "Container": n, "Name": n, "ID": id, "CPUPerc": cpu, "MemUsage": usage,
                        "MemPerc": percent, "NetIO": "--", "BlockIO": "--",
                        "PIDs": tasks,
                    });
                    let f = f.strip_prefix("table").map_or(&f[..], str::trim);
                    println!("{}", template_value(&f.replace("\\t", "\t"), &row));
                }
            }
        }
        if once || interrupted() {
            return 0;
        }
    }
}

/// The memory limit of a container: the one asked for, or the one every container gets.
pub fn memory_limit(name: &str) -> u64 {
    c::spec(name)
        .get("file")
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| crate::compose::parse(&t).ok())
        .and_then(|m| m.memory)
        .filter(|&m| m > 0)
        .unwrap_or_else(|| crate::sandbox::default_memory() as u64)
}

/// 1234567 as `1.18MiB`, the way `docker stats` writes sizes.
fn binary_size(bytes: f64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let (mut v, mut i) = (bytes, 0);
    while v >= 1024.0 && i + 1 < units.len() {
        v /= 1024.0;
        i += 1;
    }
    let decimals = if v >= 100.0 {
        1
    } else if v >= 10.0 {
        2
    } else {
        3
    };
    let text = format!("{v:.decimals$}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        &text
    };
    format!("{text}{}", units[i])
}

pub fn prune(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &["--filter"]);
    if let Err(e) = unknown(&flags, &["-f", "--force", "--filter"]) {
        return fail(e);
    }
    if !ops.is_empty() {
        return fail("container prune: accepts no arguments");
    }
    let mut label: Vec<String> = Vec::new();
    let mut until: Option<u64> = None;
    for (k, v) in &flags {
        if k == "--filter" {
            let f = v.clone().unwrap_or_default();
            match f.split_once('=') {
                Some(("label", l)) => label.push(l.to_string()),
                Some(("until", t)) => {
                    until = crate::images::parse_time(t).or_else(|| {
                        let d = t.trim_end_matches(|c: char| !c.is_ascii_digit());
                        let secs = d.parse::<u64>().ok()?
                            * match t.chars().last()? {
                                'h' => 3600,
                                'm' => 60,
                                's' => 1,
                                'd' => 86400,
                                _ => return None,
                            };
                        Some(c::now().saturating_sub(secs))
                    })
                }
                _ => return fail(format!("invalid filter '{f}'")),
            }
        }
    }
    if !crate::resources::confirm(&flags, "This will remove all stopped containers.") {
        return 0;
    }
    println!("Deleted Containers:");
    let mut bytes = 0u64;
    for n in c::names() {
        if c::running(&n).is_some() {
            continue;
        }
        let st = c::read(&n);
        if until.is_some_and(|u| {
            st.get("created")
                .and_then(|t| t.parse::<u64>().ok())
                .is_some_and(|t| t >= u)
        }) {
            continue;
        }
        let labels = c::spec(&n).get("labels").cloned().unwrap_or_default();
        if !label
            .iter()
            .all(|l| labels.split(',').any(|x| x == l) || labels.contains(l.as_str()))
        {
            continue;
        }
        bytes += dir_size(&c::dir(&n));
        println!("{}", st.get("id").cloned().unwrap_or_else(|| n.clone()));
        crate::resources::container_event(&n, "destroy");
        c::remove_keeping_volumes(&n);
    }
    println!("\nTotal reclaimed space: {}", crate::images::human(bytes));
    0
}

fn dir_size(p: &std::path::Path) -> u64 {
    std::fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let m = e.metadata();
            match m {
                Ok(m) if m.is_dir() => dir_size(&e.path()),
                Ok(m) => m.len(),
                Err(_) => 0,
            }
        })
        .sum()
}

// ---- requests to a running container: exec, cp, diff, export ------------------------------

/// Like `split_flags`, but the first operand ends the options (`exec c sh -c ...`): everything after
/// it belongs to the command. Grouped short flags (`-it`) are taken apart.
pub fn split_leading(args: &[String], with_value: &[&str]) -> (Flags, Vec<String>) {
    let mut flags = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if !(a.starts_with('-') && a.len() > 1) {
            break;
        }
        i += 1;
        let (k, inline) = match a.split_once('=') {
            Some((k, v)) if a.starts_with("--") => (k.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        if with_value.contains(&k.as_str()) {
            let v = inline.or_else(|| {
                i += 1;
                args.get(i - 1).cloned()
            });
            flags.push((k, v));
        } else if !a.starts_with("--") && a.len() > 2 {
            // `-it`: each letter is a flag, the last one may take the value.
            let letters: Vec<char> = a[1..].chars().collect();
            for (j, ch) in letters.iter().enumerate() {
                let f = format!("-{ch}");
                if j + 1 == letters.len() && with_value.contains(&f.as_str()) {
                    flags.push((f, args.get(i).cloned()));
                    i += 1;
                } else {
                    flags.push((f, None));
                }
            }
        } else {
            flags.push((k, inline));
        }
    }
    (flags, args[i..].to_vec())
}

fn vals(flags: &Flags, names: &[&str]) -> Vec<String> {
    flags
        .iter()
        .filter(|(k, _)| names.contains(&k.as_str()))
        .filter_map(|(_, v)| v.clone())
        .collect()
}

/// A request in flight: the files the container answers in.
pub struct Pending {
    base: PathBuf,
    pid: u32,
    name: String,
}

impl Pending {
    /// The container's process when the request was sent.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn path(&self, ext: &str) -> PathBuf {
        self.base.with_extension(ext)
    }

    fn code(&self) -> Option<i32> {
        std::fs::read_to_string(self.path("exit"))
            .ok()
            .and_then(|t| t.trim().parse().ok())
    }

    pub fn clean(&self) {
        for e in [
            "out", "err", "exit", "in", "ineof", "size", "req", "run", "tmp", LEFT_MARK,
        ] {
            let _ = std::fs::remove_file(self.path(e));
        }
    }
}

/// The new size of the terminal of a running container.
pub fn resize(name: &str, rows: u64, cols: u64) {
    // A client resizes right after `start`: the control folder may still be on its way.
    for _ in 0..200 {
        let pid = c::running(name);
        let file = pid.and_then(|pid| {
            let own = status::get(pid, crate::tty::SIZE_FIELD).map(PathBuf::from);
            own.or_else(|| {
                Some(PathBuf::from(status::get(pid, "ctl_dir")?).join(crate::tty::SIZE_FILE))
            })
        });
        if let Some(file) = file {
            let _ = std::fs::write(file, format!("{rows} {cols}"));
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Sends a request to the running container `name` (`input` goes in first, for `-i` and `cp`).
pub fn ask(name: &str, req: serde_json::Value, input: Option<&[u8]>) -> Result<Pending, String> {
    let pid = c::running(name).ok_or_else(|| not_running(name))?;
    // The container publishes its control folder a moment after it is registered.
    let mut dir = status::get(pid, "ctl_dir");
    for _ in 0..200 {
        if dir.is_some() || c::running(name) != Some(pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        dir = status::get(pid, "ctl_dir");
    }
    let dir = dir
        .map(PathBuf::from)
        .ok_or("the container has no control channel")?;
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    // With who waits for the answer: the folder is there until it has it.
    let base = dir.join(format!("elfo-op-{pid}-{n}-{}", std::process::id()));
    let p = Pending {
        base,
        pid,
        name: name.to_string(),
    };
    if let Some(d) = input {
        std::fs::write(p.path("in"), d).map_err(|e| e.to_string())?;
    }
    let tmp = p.path("tmp");
    std::fs::write(&tmp, req.to_string()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, p.path("req")).map_err(|e| e.to_string())?;
    Ok(p)
}

/// Streams the answer to our stdout/stderr until the container says it is done. `capture`: the
/// standard output is not shown, it is returned.
fn finish(p: &Pending, capture: bool) -> (i32, Vec<u8>) {
    catch_ctrl_c();
    let (mut oo, mut eo) = (0u64, 0u64);
    let mut kept = Vec::new();
    let mut drain = |kept: &mut Vec<u8>| {
        for (ext, off, is_out) in [("out", &mut oo, true), ("err", &mut eo, false)] {
            if let Ok(mut f) = File::open(p.path(ext))
                && f.seek(SeekFrom::Start(*off)).is_ok()
            {
                let mut buf = Vec::new();
                if f.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                    *off += buf.len() as u64;
                    if is_out {
                        if capture {
                            kept.extend_from_slice(&buf);
                        } else {
                            let _ = std::io::stdout().write_all(&buf);
                            let _ = std::io::stdout().flush();
                        }
                    } else {
                        let _ = std::io::stderr().write_all(&buf);
                    }
                }
            }
        }
    };
    // The exit file wakes it at once; output is still looked at on the timer.
    let watch = status::DirWatch::new(p.base.parent().unwrap_or(std::path::Path::new(".")));
    let code = loop {
        if let Some(code) = p.code() {
            drain(&mut kept);
            break code;
        }
        drain(&mut kept);
        if c::running(&p.name) != Some(p.pid) {
            // It may have answered and ended since the code was looked at.
            drain(&mut kept);
            break p.code().unwrap_or(137);
        }
        if DETACHED.load(SeqCst) {
            // The container clears up after the command.
            return (0, kept);
        }
        if interrupted() {
            break 130;
        }
        watch.wait(Duration::from_millis(30));
    };
    p.clean();
    (code, kept)
}

/// What the daemon says to `exec` in a paused container.
pub fn exec_paused(name: &str) -> String {
    format!("Container {name} is paused, unpause the container before exec")
}

/// What the daemon says to `attach` to a paused container.
pub fn attach_paused(name: &str) -> String {
    format!("container {name} is paused, unpause the container before attach")
}

pub fn exec(args: &[String]) -> i32 {
    let with = [
        "-e",
        "--env",
        "-w",
        "--workdir",
        "-u",
        "--user",
        "--env-file",
        "--detach-keys",
    ];
    let (flags, rest) = split_leading(args, &with);
    if let Err(e) = unknown(
        &flags,
        &[
            "-d",
            "--detach",
            "-e",
            "--env",
            "-w",
            "--workdir",
            "-u",
            "--user",
            "-i",
            "--interactive",
            "-t",
            "--tty",
            "--env-file",
            "--privileged",
            "--detach-keys",
        ],
    ) {
        return fail(e);
    }
    let [name, command @ ..] = rest.as_slice() else {
        return fail("exec needs a container and a command");
    };
    if command.is_empty() {
        return fail("exec needs a command");
    }
    let name = match target(name) {
        Ok(n) => n,
        Err(e) => return fail(e),
    };
    let mut env: Vec<String> = Vec::new();
    for f in vals(&flags, &["--env-file"]) {
        match std::fs::read_to_string(&f) {
            Ok(t) => env.extend(
                crate::compose::parse_env_file(&t)
                    .into_iter()
                    .map(|(k, v)| format!("{k}={v}")),
            ),
            Err(e) => return fail(format!("{f}: {e}")),
        }
    }
    // After the files, over which it wins. As the Docker CLI: a name alone takes the value it has
    // here.
    env.extend(
        vals(&flags, &["-e", "--env"])
            .into_iter()
            .filter_map(|e| match e.contains('=') {
                true => Some(e),
                false => std::env::var(&e).ok().map(|v| format!("{e}={v}")),
            }),
    );
    if c::running(&name).is_some_and(status::paused) {
        return fail(daemon(exec_paused(&name)));
    }
    let keys = match detach_keys(val(&flags, &["--detach-keys"]).unwrap_or("")) {
        Ok(k) => k,
        Err(e) => return fail(e),
    };
    let detach = has(&flags, &["-d", "--detach"]);
    // `-i`: the input is streamed while the command runs (see `feed_stdin`).
    let interactive = has(&flags, &["-i", "--interactive"]) && !detach;
    let tty = has(&flags, &["-t", "--tty"]);
    // `ELFO_TTY=1`: the caller is the terminal, over pipes (a gateway frontend).
    let piped = std::env::var_os("ELFO_TTY").is_some_and(|v| v == "1");
    if tty && interactive && !piped && !crate::tty::stdin_is_console() {
        return client_fail("the input device is not a TTY");
    }
    let req = json!({
        "kind": "exec",
        "argv": command,
        "env": env,
        "workdir": val(&flags, &["-w", "--workdir"]).unwrap_or(""),
        "user": val(&flags, &["-u", "--user"]).unwrap_or(""),
        "stdin": interactive,
        "tty": tty,
        "detach": detach,
    });
    let p = match ask(&name, req, interactive.then_some(&[][..])) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    if detach {
        return 0;
    }
    if tty {
        let (file, size) = (p.path("size"), crate::tty::window_size());
        let publish = move |(rows, cols)| {
            let _ = std::fs::write(&file, format!("{rows} {cols}"));
        };
        publish(size);
        crate::tty::watch_size(size, publish);
    }
    if tty && interactive {
        crate::tty::grab_console(true);
        let base = p.path("in");
        // The command goes on without this window, or without its client.
        *LEFT.lock().expect("exec mutex poisoned") = Some(p.path(LEFT_MARK));
        // SAFETY: a function with the signature of a console handler.
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_exec_event), 1);
        }
        std::thread::spawn(move || feed_terminal(&base, keys));
    } else if interactive {
        let base = p.path("in");
        std::thread::spawn(move || feed_stdin(&base));
    }
    let code = finish(&p, false).0;
    crate::tty::restore();
    code
}

/// The file that tells the container that the client of an `exec` left it running.
pub const LEFT_MARK: &str = "left";
static LEFT: Mutex<Option<PathBuf>> = Mutex::new(None);

unsafe extern "system" fn on_exec_event(event: u32) -> i32 {
    if event >= 2
        && let Ok(mark) = LEFT.lock()
        && let Some(mark) = mark.as_ref()
    {
        let _ = std::fs::write(mark, b"");
        return 1;
    }
    // The next handler's.
    0
}

/// `exec -it`: the keys of this console, for the terminal in the container.
fn feed_terminal(file: &std::path::Path, keys: Vec<u8>) {
    let mut escape = crate::attach::Escape::new(keys);
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(file) {
        crate::tty::read_keyboard(|keys| {
            let (typed, detach) = escape.pass(keys);
            let taken = f.write_all(&typed).is_ok();
            if detach {
                let _ = std::fs::write(file.with_extension(LEFT_MARK), b"");
                DETACHED.store(true, SeqCst);
            }
            taken && !detach
        });
    }
}

/// Copies our stdin to the container's `exec -i` as it arrives: chunks are appended to the `in`
/// file and the end of the input is marked by `ineof`.
fn feed_stdin(file: &std::path::Path) {
    let mut f = match std::fs::OpenOptions::new().append(true).open(file) {
        Ok(f) => f,
        Err(_) => return,
    };
    let mut buf = vec![0u8; 16 << 10];
    let mut stdin = std::io::stdin().lock();
    loop {
        match stdin.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if f.write_all(&buf[..n]).is_err() {
                    return;
                }
            }
        }
    }
    let _ = std::fs::write(file.with_extension("ineof"), b"");
}

pub fn diff(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &[]);
    if let Err(e) = unknown(&flags, &[]) {
        return fail(e);
    }
    let [name] = names.as_slice() else {
        return fail("diff needs a container");
    };
    let name = match target(name) {
        Ok(n) => n,
        Err(e) => return fail(e),
    };
    match request(&name, json!({"kind": "diff"}), None) {
        Ok((code, out)) => {
            print!("{}", String::from_utf8_lossy(&out));
            code
        }
        Err(e) => fail(e),
    }
}

/// Asks for something about the files of a container. A running one answers by itself; a stopped
/// one is read from its saved layer. The answer is returned, not shown.
fn request(
    name: &str,
    req: serde_json::Value,
    input: Option<&[u8]>,
) -> Result<(i32, Vec<u8>), String> {
    if c::running(name).is_some() {
        let p = ask(name, req, input)?;
        let (code, out) = finish(&p, true);
        return Ok((code, out));
    }
    if !c::exists(name) {
        return Err(no_container(name));
    }
    let (code, out, err) = crate::layer::serve_stopped(name, &req, input)?;
    eprint!("{err}");
    Ok((code, out))
}

/// The flat file system of a running container, as a tar.
pub fn dump_of(name: &str) -> Result<Vec<u8>, String> {
    let (code, out) = request(name, json!({"kind": "dump"}), None)?;
    if code == 0 {
        Ok(out)
    } else {
        Err(format!("could not read the file system of {name}"))
    }
}

pub fn export(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &["-o", "--output"]);
    if let Err(e) = unknown(&flags, &["-o", "--output"]) {
        return fail(e);
    }
    let [name] = names.as_slice() else {
        return fail("export needs a container");
    };
    let r = target(name).and_then(|n| dump_of(&n));
    match r {
        Ok(tar) => match val(&flags, &["-o", "--output"]) {
            Some(f) => std::fs::write(f, tar).map_or_else(|e| fail(format!("{f}: {e}")), |()| 0),
            None => std::io::stdout().write_all(&tar).map_or(1, |()| 0),
        },
        Err(e) => fail(e),
    }
}

fn host_tar(path: &std::path::Path, name: &str, w: &mut crate::tar::Writer) -> std::io::Result<()> {
    use crate::tar::{DIR, FILE, Item};
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() {
        if !name.is_empty() {
            w.write(&Item {
                path: format!("{name}/"),
                kind: DIR,
                mode: 0o755,
                ..Item::default()
            });
        }
        for e in std::fs::read_dir(path)? {
            let e = e?;
            let n = e.file_name().to_string_lossy().to_string();
            let child = if name.is_empty() {
                n
            } else {
                format!("{name}/{n}")
            };
            host_tar(&e.path(), &child, w)?;
        }
    } else {
        w.write(&Item {
            path: name.to_string(),
            kind: FILE,
            mode: if meta.permissions().readonly() {
                0o444
            } else {
                0o644
            },
            data: std::fs::read(path)?,
            ..Item::default()
        });
    }
    Ok(())
}

/// Unpacks tar `items` at `dest` on the host (an existing folder: inside it; otherwise `dest` is the
/// new name of the root).
fn unpack_host(items: &[crate::tar::Item], dest: &std::path::Path) -> Result<(), String> {
    let into = dest.is_dir();
    let root = items
        .first()
        .map(|i| {
            i.path
                .trim_end_matches('/')
                .split('/')
                .next()
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default();
    for it in items {
        let rel = it.path.trim_end_matches('/');
        let inside = match rel.strip_prefix(root.as_str()) {
            Some(rest) if !into => rest,
            _ => rel,
        };
        let target = crate::files::host_join(dest, inside)?;
        // Writing over a link would write wherever it points.
        if it.kind != crate::tar::LINK && target.is_symlink() {
            return Err(format!(
                "{}: will not write through a link",
                target.display()
            ));
        }
        let e = |x: std::io::Error| format!("{}: {x}", target.display());
        match it.kind {
            crate::tar::DIR => std::fs::create_dir_all(&target).map_err(e)?,
            crate::tar::LINK => {
                // A symbolic link on Windows needs a privilege most users lack: keep the target text.
                if let Some(p) = target.parent() {
                    std::fs::create_dir_all(p).map_err(e)?;
                }
                let _ = std::fs::remove_file(&target);
                if std::os::windows::fs::symlink_file(&it.target, &target).is_err() {
                    std::fs::write(&target, it.target.as_bytes()).map_err(e)?;
                }
            }
            _ => {
                if let Some(p) = target.parent() {
                    std::fs::create_dir_all(p).map_err(e)?;
                }
                std::fs::write(&target, &it.data).map_err(e)?;
            }
        }
    }
    Ok(())
}

pub fn cp(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &[]);
    if let Err(e) = unknown(
        &flags,
        &["-a", "--archive", "-L", "--follow-link", "-q", "--quiet"],
    ) {
        return fail(e);
    }
    let [src, dst] = ops.as_slice() else {
        return fail("cp needs a source and a destination");
    };
    // `name:path`, but `C:\dir` is a host path.
    let split = |s: &str| -> Option<(String, String)> {
        let (n, p) = s.split_once(':')?;
        (!n.contains(['/', '\\']) && (n.len() > 1 || c::resolve(n).is_some()))
            .then(|| (n.to_string(), p.to_string()))
    };
    match (split(src), split(dst)) {
        (Some(_), Some(_)) => fail("copying between containers is not supported"),
        (None, None) => fail("one of the two sides must be CONTAINER:PATH"),
        (Some((n, p)), None) => {
            let name = match target(&n) {
                Ok(n) => n,
                Err(e) => return fail(e),
            };
            let req = json!({"kind": "cp-out", "path": p});
            let tar = match request(&name, req, None) {
                Ok((code, out)) => {
                    if code != 0 {
                        return code;
                    }
                    out
                }
                Err(e) => return fail(e),
            };
            if dst == "-" {
                return std::io::stdout().write_all(&tar).map_or(1, |()| 0);
            }
            match crate::tar::read(&tar).and_then(|i| unpack_host(&i, std::path::Path::new(dst))) {
                Ok(()) => 0,
                Err(e) => fail(e),
            }
        }
        (None, Some((n, p))) => {
            let name = match target(&n) {
                Ok(n) => n,
                Err(e) => return fail(e),
            };
            let mut w = crate::tar::Writer::default();
            let (root, label) = if src == "-" {
                (None, String::new())
            } else {
                let path = std::path::Path::new(src.as_str());
                let contents = src.ends_with("/.") || src.ends_with("\\.");
                let trimmed = src.trim_end_matches(['.', '/', '\\']);
                let path = if contents {
                    std::path::Path::new(trimmed)
                } else {
                    path
                };
                let label = if contents {
                    String::new()
                } else {
                    path.file_name()
                        .map(|f| f.to_string_lossy().to_string())
                        .unwrap_or_default()
                };
                (Some(path.to_path_buf()), label)
            };
            let bytes = match root {
                Some(path) => {
                    if let Err(e) = host_tar(&path, &label, &mut w) {
                        return fail(format!("{src}: {e}"));
                    }
                    w.close()
                }
                None => {
                    let mut d = Vec::new();
                    let _ = std::io::stdin().read_to_end(&mut d);
                    d
                }
            };
            let req = json!({"kind": "cp-in", "path": p, "name": label});
            match request(&name, req, Some(&bytes)) {
                Ok((code, _)) => code,
                Err(e) => fail(e),
            }
        }
    }
}

/// `docker attach`: the output of the container until it ends, and its input.
pub fn attach(args: &[String]) -> i32 {
    let (flags, names) = split_flags(args, &["--detach-keys"]);
    if let Err(e) = unknown(&flags, &["--no-stdin", "--sig-proxy", "--detach-keys"]) {
        return fail(e);
    }
    let [name] = names.as_slice() else {
        return fail("attach needs a container");
    };
    let begin = || {
        let keys = detach_keys(val(&flags, &["--detach-keys"]).unwrap_or(""))?;
        Ok::<_, String>((keys, target(name)?))
    };
    let (keys, name) = match begin() {
        Ok(b) => b,
        Err(e) => return fail(e),
    };
    let pid = match c::running(&name) {
        Some(p) if status::paused(p) => return client_fail(ATTACH_PAUSED),
        Some(p) => p,
        None => return client_fail(ATTACH_STOPPED),
    };
    let tty = service_doc(&name)["tty"] == true;
    let input = !is_on(&flags, "--no-stdin", false) && c::takes_input(&name);
    // `ELFO_TTY=1`: the caller is the terminal, over pipes.
    let piped = std::env::var_os("ELFO_TTY").is_some_and(|v| v == "1");
    if tty && input && !piped && !crate::tty::stdin_is_console() {
        return client_fail(
            "cannot attach stdin to a TTY-enabled container because stdin is not a terminal",
        );
    }
    let proxy = is_on(&flags, "--sig-proxy", true) && !tty;
    Session {
        name,
        tty,
        input,
        proxy,
        keys,
    }
    .join(pid)
}

/// The volumes of a container, as the entries of a service's `volumes` (for `volumes_from`).
pub fn container_volumes(name: &str) -> Result<Vec<crate::yaml::Value>, String> {
    use crate::yaml::Value;
    let path = c::dir(name).join("compose.json");
    let text = std::fs::read_to_string(&path).map_err(|_| no_container(name))?;
    let doc = crate::yaml::parse(&text)?;
    let services = doc
        .map()
        .and_then(|m| m.iter().find(|(k, _)| k == "services"))
        .and_then(|(_, v)| v.map())
        .ok_or("the container has no volumes")?;
    let volumes = services
        .iter()
        .find_map(|(_, s)| s.map()?.iter().find(|(k, _)| k == "volumes"))
        .map(|(_, v)| v.clone());
    Ok(match volumes {
        Some(Value::List(l)) => l,
        _ => Vec::new(),
    })
}
