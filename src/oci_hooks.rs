//! The OCI runtime hooks of CDI specs, run as `runc` runs them.
//!
//! The container's files live in the memory of the process that runs it, so that process drives
//! the hooks. A Linux program (ELF or `#!`) runs inside the container, where the bundle's
//! `root.path` is `/`. A Windows program belongs to the host: the process outside the sandbox
//! runs it ([`serve`]) over a copy of the rootfs in a folder, and what the hook changed there
//! goes back into the container. `poststop` runs when the container's memory is gone, so the
//! container leaves a copy of its rootfs in the bundle before it ends ([`keep_rootfs`]).

use crate::compose::Manifest;
use crate::files::{self, S_IFDIR, S_IFMT, S_IFREG, ops};
use crate::image::Node;
use crate::{process, status};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The hook names of the runtime specification, in the order they run.
pub const STAGES: [&str; 6] = [
    "prestart",
    "createRuntime",
    "createContainer",
    "startContainer",
    "poststart",
    "poststop",
];
const CREATE_CONTAINER: usize = 2;
const START_CONTAINER: usize = 3;
const POSTSTART: usize = 4;
const POSTSTOP: usize = 5;

/// The `status` of the state JSON at each stage, as `runc` 1.4 reports it.
const STATUS: [&str; 6] = [
    "creating", "creating", "creating", "created", "created", "stopped",
];

const OCI_VERSION: &str = "1.2.0";
/// The id of the container, for the hooks' state (set by the process that starts the sandbox).
const VAR_ID: &str = "ELFO_HOOK_ID";
/// Where the hook programs and the bundle of the Linux hooks are inside the container.
const GUEST_DIR: &str = "/.elfo-hooks";
/// The environment of a Linux hook that declares none.
const PATH: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// One hook of a spec.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Hook {
    /// Index in [`STAGES`].
    pub stage: usize,
    pub path: String,
    pub args: Vec<String>,
    pub env: Vec<String>,
    /// Seconds.
    pub timeout: Option<u64>,
}

/// How a hook that could not run or failed is told, as `runc` words it.
fn failure(stage: usize, n: usize, what: impl std::fmt::Display) -> String {
    format!(
        "failed to create task for container: error running {} hook #{n}: {what}",
        STAGES[stage]
    )
}

fn of_stage(hooks: &[Hook], stage: usize) -> impl Iterator<Item = (usize, &Hook)> {
    hooks.iter().filter(move |h| h.stage == stage).enumerate()
}

/// The folder of the bundle, in the control folder: the guest process and the host both reach it.
fn bundle(ctl: &Path, id: u32) -> PathBuf {
    ctl.join(format!("hooks-{id}"))
}

fn state(stage: usize, id: &str, pid: Option<u32>, bundle: &str, m: &[(String, String)]) -> String {
    let mut s = json!({
        "ociVersion": OCI_VERSION,
        "id": id,
        "status": STATUS[stage],
        "bundle": bundle,
    });
    if let Some(pid) = pid {
        s["pid"] = json!(pid);
    }
    if !m.is_empty() {
        s["annotations"] = object(m);
    }
    s.to_string()
}

fn object(pairs: &[(String, String)]) -> Value {
    Value::Object(
        pairs
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect(),
    )
}

fn annotations(m: &Manifest) -> Vec<(String, String)> {
    m.limits
        .list("annotations")
        .iter()
        .filter_map(|a| a.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The number of the container, which the control folder's files go by. A restart policy runs
/// it in a process of its own.
fn container() -> u32 {
    status::current_id().unwrap_or_else(std::process::id)
}

// ---- host side ----

struct Host {
    hooks: Vec<Hook>,
    id: String,
    annotations: Vec<(String, String)>,
    /// The Windows hooks that already ran: the guest may not ask for one twice.
    done: HashSet<(usize, usize)>,
}

impl Host {
    fn new(m: &Manifest, id: &str) -> Host {
        Host {
            hooks: m.hooks.clone(),
            id: id.to_string(),
            annotations: annotations(m),
            done: HashSet::new(),
        }
    }
}

static HOST: Mutex<Option<Host>> = Mutex::new(None);

/// Keeps the hooks of the container about to start, in the process that stays outside it.
///
/// # Safety
/// No other thread of this process may be running.
pub unsafe fn prepare_host(m: &Manifest, id: &str) {
    if m.hooks.is_empty() {
        return;
    }
    // SAFETY: the caller's.
    unsafe { std::env::set_var(VAR_ID, id) };
    *HOST.lock().expect("hooks mutex poisoned") = Some(Host::new(m, id));
}

/// The file of a hook's `path`: a Unix path is under the Elfo folder, which stands for the root
/// of the host, as the spec folders do.
fn host_path(path: &str) -> PathBuf {
    match path.strip_prefix('/') {
        Some(rest) if !rest.starts_with('/') => crate::store::home().join(rest.replace('/', "\\")),
        _ => PathBuf::from(path),
    }
}

/// Whether a program of the host is a Linux one.
fn is_linux(path: &Path) -> std::io::Result<bool> {
    let mut magic = [0u8; 4];
    let n = std::io::Read::read(&mut File::open(path)?, &mut magic)?;
    Ok(magic[..n].starts_with(b"\x7fELF") || magic[..n].starts_with(b"#!"))
}

const REQUEST_PROGRAM: u8 = 0;
const REQUEST_RUN: u8 = 1;
const PROGRAM_WINDOWS: u8 = 0;
const PROGRAM_LINUX: u8 = 1;
const PROGRAM_ERROR: u8 = 2;

/// Answers the container about one of its hooks: `[kind, stage, number]`. `pid` is the
/// container's process and `ctl` the control folder it shares with this one.
pub fn serve(request: &[u8], pid: u32, ctl: &Path) -> Vec<u8> {
    let [kind, stage, n] = *request else {
        return vec![PROGRAM_ERROR];
    };
    let (stage, n) = (usize::from(stage), usize::from(n));
    let mut guard = HOST.lock().expect("hooks mutex poisoned");
    let found = guard.as_ref().filter(|_| stage < POSTSTOP).and_then(|h| {
        let hook = of_stage(&h.hooks, stage).nth(n)?.1.clone();
        Some((hook, h.id.clone(), h.annotations.clone()))
    });
    let Some((hook, id, notes)) = found else {
        return vec![PROGRAM_ERROR];
    };
    let program = host_path(&hook.path);
    match kind {
        REQUEST_PROGRAM => {
            let answer = is_linux(&program).and_then(|linux| {
                Ok(match linux {
                    true => [&[PROGRAM_LINUX][..], &fs::read(&program)?].concat(),
                    false => vec![PROGRAM_WINDOWS],
                })
            });
            answer.unwrap_or_else(|_| {
                let text = format!("fork/exec {}: no such file or directory", hook.path);
                [&[PROGRAM_ERROR][..], text.as_bytes()].concat()
            })
        }
        REQUEST_RUN => {
            let first = guard.as_mut().is_some_and(|h| h.done.insert((stage, n)));
            drop(guard);
            if !first {
                return b"already run".to_vec();
            }
            let dir = bundle(ctl, container());
            let cwd = match stage {
                CREATE_CONTAINER => dir.join("rootfs"),
                _ => dir.clone(),
            };
            let text = state(stage, &id, Some(pid), &dir.to_string_lossy(), &notes);
            run_windows(&hook, &program, &cwd, &dir, &text)
                .err()
                .unwrap_or_default()
                .into_bytes()
        }
        _ => vec![PROGRAM_ERROR],
    }
}

/// Runs a Windows program of the host with the state on its input.
fn run_windows(
    hook: &Hook,
    program: &Path,
    cwd: &Path,
    scratch: &Path,
    state: &str,
) -> Result<(), String> {
    let mut command = Command::new(program);
    command.args(hook.args.iter().skip(1));
    // The hook's environment replaces the runtime's, which is inherited when it declares none.
    if !hook.env.is_empty() {
        command.env_clear();
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        command.envs(hook.env.iter().filter_map(|e| e.split_once('=')));
    }
    run_command(command, hook, cwd, scratch, state)
}

fn run_command(
    mut command: Command,
    hook: &Hook,
    cwd: &Path,
    scratch: &Path,
    state: &str,
) -> Result<(), String> {
    let pid = std::process::id();
    let [input, out, err] = ["in", "out", "err"].map(|x| scratch.join(format!("hook-{pid}.{x}")));
    let io = |e: std::io::Error| e.to_string();
    fs::write(&input, state).map_err(io)?;
    command
        .current_dir(cwd)
        .stdin(Stdio::from(File::open(&input).map_err(io)?))
        .stdout(Stdio::from(File::create(&out).map_err(io)?))
        .stderr(Stdio::from(File::create(&err).map_err(io)?));
    let (mut child, job) = crate::job::Job::spawn(&mut command)
        .map_err(|e| format!("fork/exec {}: {e}", hook.path))?;
    let start = Instant::now();
    let limit = hook.timeout.map(Duration::from_secs);
    let status = loop {
        if let Some(status) = child.try_wait().map_err(io)? {
            break Some(status);
        }
        if limit.is_some_and(|l| start.elapsed() >= l) {
            // With what it started.
            job.end();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let text = |p: &Path| String::from_utf8_lossy(&fs::read(p).unwrap_or_default()).into_owned();
    let result = match status {
        Some(s) if s.success() => Ok(()),
        Some(s) => Err(format!(
            "exit status {}, stdout: {}, stderr: {}",
            s.code().unwrap_or(-1),
            text(&out),
            text(&err)
        )),
        None => Err(timed_out(hook)),
    };
    for p in [input, out, err] {
        let _ = fs::remove_file(p);
    }
    result
}

fn timed_out(hook: &Hook) -> String {
    format!(
        "hook ran past specified timeout of {}.0s",
        hook.timeout.unwrap_or(0)
    )
}

/// `poststop`: after the container is gone. A failure is only a warning. Does nothing the second
/// time, or if the container was never created.
fn poststop() {
    let Some(host) = HOST.lock().expect("hooks mutex poisoned").take() else {
        return;
    };
    let me = container();
    let Some(ctl) = status::get(me, "ctl_dir").map(PathBuf::from) else {
        return;
    };
    let ctl = if ctl.is_dir() { ctl } else { status::ctl_dir() };
    let dir = bundle(&ctl, me);
    if !dir.join("config.json").is_file() {
        return;
    }
    // What `keep_rootfs` left; empty for a container that was killed before it could.
    let _ = fs::create_dir_all(dir.join("rootfs"));
    for (n, hook) in of_stage(&host.hooks, POSTSTOP) {
        let program = host_path(&hook.path);
        let result = match is_linux(&program) {
            Err(_) => Err(format!(
                "fork/exec {}: no such file or directory",
                hook.path
            )),
            Ok(false) => {
                let text = state(
                    POSTSTOP,
                    &host.id,
                    None,
                    &dir.to_string_lossy(),
                    &host.annotations,
                );
                run_windows(hook, &program, &dir, &dir, &text)
            }
            Ok(true) => run_linux_outside(hook, &program, &dir, &host),
        };
        if let Err(e) = result {
            eprintln!("[loader] warning: error running poststop hook #{n}: {e}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

/// A Linux program of the host with no container left: a loader of its own, whose root is the
/// bundle.
fn run_linux_outside(hook: &Hook, program: &Path, dir: &Path, host: &Host) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // The program must be inside the root it sees, and the loader names it after its file: a
    // multi-call binary looks at that name.
    let name = hook.args.first().and_then(|a| Path::new(a).file_name());
    let inside = dir.join(name.unwrap_or_else(|| "hook".as_ref()));
    fs::copy(program, &inside).map_err(|e| e.to_string())?;
    let config = fs::read_to_string(dir.join("config.json")).map_err(|e| e.to_string())?;
    let mut config: Value = serde_json::from_str(&config).map_err(|e| e.to_string())?;
    config["root"]["path"] = json!("rootfs");
    fs::write(dir.join("config.json"), config.to_string()).map_err(|e| e.to_string())?;
    let mut command = Command::new(exe);
    command.arg(&inside).args(hook.args.iter().skip(1));
    command.env_clear();
    for name in ["SystemRoot", "TEMP", "TMP", "LOCALAPPDATA", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(name) {
            command.env(name, v);
        }
    }
    command.envs(hook.env.iter().filter_map(|e| e.split_once('=')));
    command.env("ELFO_ROOT", dir);
    let text = state(POSTSTOP, &host.id, None, "/", &host.annotations);
    run_command(command, hook, dir, dir, &text)
}

// ---- container side ----

struct Guest {
    hooks: Vec<Hook>,
    id: String,
    annotations: Vec<(String, String)>,
    /// The config.json of the bundle, without `root.path`.
    config: Value,
}

static GUEST: Mutex<Option<std::sync::Arc<Guest>>> = Mutex::new(None);
/// The `poststart` hooks are still running: the end of the container waits for them.
static STARTING: AtomicBool = AtomicBool::new(false);

/// Keeps the hooks in the process that will run the container.
pub fn prepare_guest(m: &Manifest, argv: &[String], envp: &[String], hostname: &str) {
    if m.hooks.is_empty() {
        return;
    }
    let notes = annotations(m);
    let cwd = if m.workdir.is_empty() {
        "/"
    } else {
        &m.workdir
    };
    let mut config = json!({
        "ociVersion": OCI_VERSION,
        "root": {"path": "", "readonly": m.read_only},
        "process": {"args": argv, "env": envp, "cwd": cwd},
        "hostname": hostname,
    });
    if !notes.is_empty() {
        config["annotations"] = object(&notes);
    }
    let id = std::env::var(VAR_ID).unwrap_or_default();
    // Below a Job alone there is nobody to ask: this process has the files of the host.
    HOST.lock()
        .expect("hooks mutex poisoned")
        .get_or_insert_with(|| Host::new(m, &id));
    *GUEST.lock().expect("hooks mutex poisoned") = Some(std::sync::Arc::new(Guest {
        hooks: m.hooks.clone(),
        id,
        annotations: notes,
        config,
    }));
}

fn guest() -> Option<std::sync::Arc<Guest>> {
    GUEST.lock().expect("hooks mutex poisoned").clone()
}

/// The bundle folder of this container.
fn own_bundle() -> PathBuf {
    bundle(&status::ctl_dir(), container())
}

fn ask(kind: u8, stage: usize, n: usize) -> Vec<u8> {
    let request = [kind, stage as u8, n as u8];
    if crate::hostfs::remote() {
        crate::hostfs::hook(&request).unwrap_or_else(|_| vec![PROGRAM_ERROR])
    } else {
        serve(&request, std::process::id(), &status::ctl_dir())
    }
}

/// `prestart`, `createRuntime`, `createContainer` and `startContainer`, before the program.
pub fn before_start() -> Result<(), String> {
    let Some(g) = guest() else {
        return Ok(());
    };
    let dir = own_bundle();
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut config = g.config.clone();
    config["root"]["path"] = json!(dir.join("rootfs").to_string_lossy());
    fs::write(dir.join("config.json"), config.to_string()).map_err(|e| e.to_string())?;
    run_stages(&g, &[0, 1, CREATE_CONTAINER, START_CONTAINER])
}

/// Runs the `poststart` hooks, then `up`. False when there are none. A failure ends the
/// container.
pub fn after_start(up: fn()) -> bool {
    let Some(g) = guest().filter(|g| of_stage(&g.hooks, POSTSTART).next().is_some()) else {
        return false;
    };
    STARTING.store(true, Ordering::Release);
    let spawned = std::thread::Builder::new()
        .name("poststart".into())
        .spawn(move || {
            let result = run_stages(&g, &[POSTSTART]);
            match result {
                Ok(()) => {
                    up();
                    STARTING.store(false, Ordering::Release);
                }
                Err(e) => {
                    eprintln!("[loader] {e}");
                    record_error(&e);
                    STARTING.store(false, Ordering::Release);
                    process::exit(crate::containers::start_status(&e) as u64);
                }
            }
        });
    if spawned.is_err() {
        STARTING.store(false, Ordering::Release);
    }
    true
}

/// The end of the container's process waits for the `poststart` hooks, which are not of the
/// container: they do not end with it.
pub fn settle() {
    while STARTING.load(Ordering::Acquire) {
        // The ending thread may be inside a system call: the fork of a hook must not wait for it.
        crate::threads::run_blocking(|| std::thread::sleep(Duration::from_millis(5)));
    }
}

/// Copies the rootfs into the bundle for the `poststop` hooks, when there are any.
pub fn keep_rootfs() {
    if !guest().is_some_and(|g| of_stage(&g.hooks, POSTSTOP).next().is_some()) {
        return;
    }
    let _p = crate::threads::port_host();
    let root = own_bundle().join("rootfs");
    let _ = fs::remove_dir_all(&root);
    if let Err(e) = View::export(root) {
        eprintln!("[loader] warning: copying the rootfs for poststop: {e}");
    }
}

fn error_file(ctl: &Path, id: u32) -> PathBuf {
    ctl.join(format!("elfo-hook-error-{id}"))
}

/// Leaves why the container did not start where its record is written.
pub fn record_error(error: &str) {
    if let Some(id) = status::current_id() {
        let _ = fs::write(error_file(&status::ctl_dir(), id), error);
    }
}

/// Puts in the record why the container did not start, if it did not. In the process that stays
/// outside it, before it waits for whoever is attached: a client that waits for the start leaves
/// once it knows.
pub fn tell_error() {
    let me = container();
    let ctl = status::get(me, "ctl_dir").map_or_else(status::ctl_dir, PathBuf::from);
    if let Ok(error) = fs::read_to_string(error_file(&ctl, me)) {
        let _ = fs::remove_file(error_file(&ctl, me));
        if let Some(name) = status::get(me, "name") {
            crate::containers::set_start_error(&name, &error);
        }
    }
}

/// The end of the container, in the process that stays outside it, while its control folder is
/// still there: the error a hook left goes into the record, and `poststop` runs.
pub fn ended() {
    tell_error();
    poststop();
}

/// The rootfs copy a Windows hook works on, and what went into it.
struct View {
    root: PathBuf,
    /// Guest path to (is a folder, hash of the content, mode, uid, gid).
    entries: BTreeMap<String, (bool, u64, u32, u32, u32)>,
    /// Symbolic links are not copied, so their absence is no deletion.
    links: HashSet<String>,
}

/// The names Windows refuses get the characters of the private use area, as WSL does.
fn windows_name(name: &str) -> String {
    let last = name.chars().count().saturating_sub(1);
    name.chars()
        .enumerate()
        .map(|(i, c)| {
            let bad = c < ' ' || "<>:\"|?*\\".contains(c) || (i == last && ". ".contains(c));
            match char::from_u32(0xf000 + c as u32) {
                Some(private) if bad => private,
                _ => c,
            }
        })
        .collect()
}

fn guest_name(name: &str) -> String {
    name.chars()
        .map(|c| match u32::from(c).checked_sub(0xf000) {
            Some(low @ 0..0x80) => char::from_u32(low).unwrap_or(c),
            _ => c,
        })
        .collect()
}

fn hash(file: &Path) -> std::io::Result<u64> {
    use std::io::Read;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let (mut file, mut piece) = (File::open(file)?, vec![0; 256 << 10]);
    loop {
        match file.read(&mut piece)? {
            0 => return Ok(h.finish()),
            n => h.write(&piece[..n]),
        }
    }
}

impl View {
    fn export(root: PathBuf) -> Result<View, String> {
        let io = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
        fs::create_dir_all(&root).map_err(|e| io(&root, e))?;
        crate::store::case_sensitive(&root);
        let mut view = View {
            root,
            entries: BTreeMap::new(),
            links: HashSet::new(),
        };
        // Parents come first.
        for mut entry in files::all_names().iter().filter_map(|p| files::take(p)) {
            let n = entry.node.clone();
            if n.path == GUEST_DIR || n.path.starts_with("/.elfo-hooks/") {
                continue;
            }
            // Not every folder has an entry of its own.
            let above = Path::new(&n.path).ancestors().skip(1);
            let above: Vec<_> = above.filter_map(Path::to_str).collect();
            for folder in above.into_iter().filter(|f| *f != "/") {
                let folder = folder.to_string();
                view.entries
                    .entry(folder)
                    .or_insert((true, 0, S_IFDIR | 0o755, 0, 0));
            }
            let at = view.host(&n.path);
            if let Some(parent) = at.parent() {
                fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
            }
            let dir = n.mode & S_IFMT == S_IFDIR;
            match n.mode & S_IFMT {
                S_IFDIR => fs::create_dir_all(&at).map_err(|e| io(&at, e))?,
                S_IFREG => File::create(&at)
                    .and_then(|mut f| std::io::copy(&mut entry, &mut f))
                    .map(drop)
                    .map_err(|e| io(&at, e))?,
                _ => {
                    view.links.insert(n.path);
                    continue;
                }
            }
            let data = match dir {
                true => 0,
                false => hash(&at).map_err(|e| io(&at, e))?,
            };
            view.entries
                .insert(n.path, (dir, data, n.mode, n.uid, n.gid));
        }
        Ok(view)
    }

    fn host(&self, guest: &str) -> PathBuf {
        let mut p = self.root.clone();
        p.extend(guest.split('/').filter(|c| !c.is_empty()).map(windows_name));
        p
    }

    /// Puts into the container what the hooks changed in the folder.
    fn import(self) {
        let mut list: Vec<(char, String)> = Vec::new();
        let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
        let mut seen = HashSet::new();
        let mut folders = vec![(self.root.clone(), String::new())];
        while let Some((folder, at)) = folders.pop() {
            let entries = fs::read_dir(folder).into_iter().flatten().flatten();
            let mut entries: Vec<_> = entries.collect();
            entries.sort_by_key(fs::DirEntry::file_name);
            for e in entries {
                let Ok(kind) = e.file_type() else { continue };
                let path = format!("{at}/{}", guest_name(&e.file_name().to_string_lossy()));
                seen.insert(path.clone());
                let was = self.entries.get(&path);
                let (mode, data) = if kind.is_symlink() {
                    let Ok(target) = fs::read_link(e.path()) else {
                        continue;
                    };
                    let target = target.to_string_lossy().replace('\\', "/");
                    (0o120_777, guest_name(&target).into_bytes())
                } else if kind.is_dir() {
                    folders.push((e.path(), path.clone()));
                    if was.is_some_and(|w| w.0) {
                        continue;
                    }
                    (S_IFDIR | 0o755, Vec::new())
                } else {
                    if was.is_some_and(|w| !w.0 && hash(&e.path()).is_ok_and(|h| h == w.1)) {
                        continue;
                    }
                    let Ok(data) = fs::read(e.path()) else {
                        continue;
                    };
                    let program = data.starts_with(b"\x7fELF") || data.starts_with(b"#!");
                    let new = if program { 0o755 } else { 0o644 };
                    let mode = was.filter(|w| !w.0).map_or(S_IFREG | new, |w| w.2);
                    (mode, data)
                };
                let (uid, gid) = was.map_or((0, 0), |w| (w.3, w.4));
                list.push(('A', path.clone()));
                nodes.insert(
                    path.clone(),
                    Node {
                        path,
                        mode,
                        uid,
                        gid,
                        data: data.into(),
                    },
                );
            }
        }
        let gone = self.entries.keys().filter(|p| !seen.contains(*p));
        list.extend(gone.map(|p| ('D', p.clone())));
        list.sort_by(|a, b| a.1.cmp(&b.1));
        files::import_changes(&list, &nodes);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_stages(g: &Guest, stages: &[usize]) -> Result<(), String> {
    let mut view: Option<View> = None;
    let mut inside = false;
    let mut result = Ok(());
    'all: for &stage in stages {
        for (n, hook) in of_stage(&g.hooks, stage) {
            // `startContainer` is a path of the container; the others are paths of the host.
            let program = match stage {
                START_CONTAINER => None,
                _ => {
                    let answer = {
                        let _p = crate::threads::port_host();
                        ask(REQUEST_PROGRAM, stage, n)
                    };
                    match answer.split_first() {
                        Some((&PROGRAM_WINDOWS, _)) => {
                            result = run_on_view(&mut view, stage, n);
                            if result.is_err() {
                                break 'all;
                            }
                            continue;
                        }
                        Some((&PROGRAM_LINUX, data)) => Some(data.to_vec()),
                        other => {
                            let text = other.map_or(&[][..], |o| o.1);
                            result = Err(failure(stage, n, String::from_utf8_lossy(text)));
                            break 'all;
                        }
                    }
                }
            };
            if let Some(v) = view.take() {
                let _p = crate::threads::port_host();
                v.import();
            }
            inside = true;
            result = run_inside(g, stage, hook, n, program).map_err(|e| failure(stage, n, e));
            if result.is_err() {
                break 'all;
            }
        }
    }
    let _p = crate::threads::port_host();
    if let Some(v) = view {
        v.import();
    }
    if inside {
        files::import_changes(&[('D', GUEST_DIR.to_string())], &BTreeMap::new());
    }
    result
}

fn run_on_view(view: &mut Option<View>, stage: usize, n: usize) -> Result<(), String> {
    let _p = crate::threads::port_host();
    if view.is_none() {
        let root = own_bundle().join("rootfs");
        let exported = View::export(root)
            .map_err(|e| failure(stage, n, format!("copying the rootfs: {e}")))?;
        *view = Some(exported);
    }
    let error = ask(REQUEST_RUN, stage, n);
    match error.is_empty() {
        true => Ok(()),
        false => Err(failure(stage, n, String::from_utf8_lossy(&error))),
    }
}

/// Runs a Linux hook as a process of the container. `program` is the content of a program of
/// the host, put in the container for the time of the hooks.
fn run_inside(
    g: &Guest,
    stage: usize,
    hook: &Hook,
    n: usize,
    program: Option<Vec<u8>>,
) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };
    let gate = crate::threads::port_host();
    let bundle_dir = format!("{GUEST_DIR}/bundle");
    files::seed(GUEST_DIR, S_IFDIR | 0o755, 0, 0, &[], None)?;
    files::seed(&bundle_dir, S_IFDIR | 0o755, 0, 0, &[], None)?;
    let mut config = g.config.clone();
    config["root"]["path"] = json!("/");
    let file = S_IFREG | 0o644;
    let at = format!("{bundle_dir}/config.json");
    files::seed(&at, file, 0, 0, config.to_string().as_bytes(), None)?;
    // The container's first process, as the hook sees it from inside.
    let text = state(stage, &g.id, Some(1), &bundle_dir, &g.annotations);
    let state_file = format!("{GUEST_DIR}/state-{stage}-{n}.json");
    files::seed(&state_file, file, 0, 0, text.as_bytes(), None)?;
    let path = match program {
        Some(data) => {
            let at = format!("{GUEST_DIR}/hook-{stage}-{n}");
            files::seed(&at, S_IFREG | 0o755, 0, 0, &data, None)?;
            at
        }
        None => hook.path.clone(),
    };
    let mut argv = hook.args.clone();
    if argv.is_empty() {
        argv.push(hook.path.clone());
    }
    let mut envp = hook.env.clone();
    if envp.is_empty() {
        envp.push(PATH.to_string());
    }
    let cwd = match stage {
        CREATE_CONTAINER | START_CONTAINER => "/",
        _ => &bundle_dir,
    };
    let scratch = own_bundle();
    let outputs = ["out", "err"].map(|x| scratch.join(format!("hook-{stage}-{n}.{x}")));
    let open = |p: &Path| File::create(p).map_err(|e| format!("{}: {e}", p.display()));
    let out = files::adopt(open(&outputs[0])?, true);
    let err = files::adopt(open(&outputs[1])?, true);
    let mut h: HANDLE = std::ptr::null_mut();
    drop(gate);
    let child = process::clone_hidden(&mut h);
    if child == 0 {
        exec_hook(
            &path,
            argv,
            envp,
            cwd,
            &state_file,
            (out as u64, err as u64),
        );
    }
    let gate = crate::threads::port_host();
    files::close(out as u64);
    files::close(err as u64);
    if child < 0 {
        return Err(format!("fork/exec {}: errno {}", hook.path, -child));
    }
    drop(gate);
    let limit = hook.timeout.map_or(INFINITE, |t| {
        u32::try_from(t * 1000).unwrap_or(INFINITE - 1)
    });
    // SAFETY: the handle of the child just forked, closed once.
    let (late, code) = unsafe {
        let late = WaitForSingleObject(h, limit) == WAIT_TIMEOUT;
        if late {
            let _p = crate::threads::port_host();
            // The group the hook leads, by the number the container knows it by.
            let own = match crate::tree::virt(child as u32) {
                0 => child as u32,
                v => v,
            };
            let _ = crate::signals::kill(-i64::from(own) as u64, 9);
        }
        WaitForSingleObject(h, INFINITE);
        let mut code = 1;
        GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        (late, process::guest_exit_code(code))
    };
    let _p = crate::threads::port_host();
    let [out, err] = outputs.map(|p| {
        let text = String::from_utf8_lossy(&fs::read(&p).unwrap_or_default()).into_owned();
        let _ = fs::remove_file(p);
        text
    });
    match code {
        _ if late => Err(timed_out(hook)),
        0 => Ok(()),
        c => Err(format!("exit status {c}, stdout: {out}, stderr: {err}")),
    }
}

/// The forked process: becomes the hook.
fn exec_hook(
    path: &str,
    argv: Vec<String>,
    envp: Vec<String>,
    cwd: &str,
    state: &str,
    (out, err): (u64, u64),
) -> ! {
    crate::threads::register_main();
    // A group of its own, so that a timeout also ends what the hook started.
    crate::tree::define_group(0, 0);
    let input = files::open_at(ops::AT_FDCWD, state, 0, 0);
    if let Ok(input) = u64::try_from(input) {
        files::dup2(input, 0);
        files::close(input);
    }
    files::dup2(out, 1);
    files::dup2(err, 2);
    files::close(out);
    files::close(err);
    let say = |m: String| {
        files::write(2, format!("{m}\n").as_bytes());
        process::exit(127)
    };
    // Hooks run as root, whatever the user of the container.
    if let Err(e) = crate::cred::define_user("0") {
        say(e);
    }
    crate::caps::init();
    if let Err(e) = ops::chdir(cwd) {
        say(format!("chdir {cwd}: errno {}", -e));
    }
    match crate::exec::program(path.to_string(), argv, envp) {
        Ok(p) => crate::loader::replace(p),
        Err(e) => say(format!("fork/exec {path}: errno {}", -e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_windows_refuses_go_and_come_back() {
        for name in ["libc6:amd64.list", "a*b?c", "dot.", "space ", "plain.so.1"] {
            let w = windows_name(name);
            assert!(
                !w.contains([':', '*', '?']) && !w.ends_with(['.', ' ']),
                "{w}"
            );
            assert_eq!(guest_name(&w), name);
        }
    }

    #[test]
    fn the_state_says_the_stage_and_has_no_pid_after_the_end() {
        let notes = [("a".to_string(), "b".to_string())];
        let s = state(CREATE_CONTAINER, "x", Some(1), "/b", &notes);
        let v: Value = serde_json::from_str(&s).expect("json");
        assert_eq!(v["status"], "creating");
        assert_eq!(v["pid"], 1);
        assert_eq!(v["annotations"]["a"], "b");
        let v: Value = serde_json::from_str(&state(POSTSTOP, "x", None, "/b", &[])).expect("json");
        assert_eq!(v["status"], "stopped");
        assert!(v.get("pid").is_none() && v.get("annotations").is_none());
    }
}
