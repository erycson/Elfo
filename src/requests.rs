//! Requests that reach a running container from outside: `exec`, `cp`, `diff`, `export`, `commit`.
//! The guest's files and processes live in the memory of the container, so only the container can serve
//! them. The caller leaves `elfo-op-<id>-<n>.req` (JSON) in the control folder; the control thread picks it
//! up and answers in `.out`, `.err` and, last, `.exit`.

use crate::files::{self, ops};
use crate::layer::{PIECE, Unhurried};
use crate::sys::errno::{EACCES, EBUSY, ENOENT, ENOTDIR};
use crate::{process, status, tar};
use serde_json::Value;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    WIN32_FIND_DATAW,
};

struct Env {
    envp: Vec<String>,
    workdir: String,
    user: String,
}

static ENV: Mutex<Option<Env>> = Mutex::new(None);

/// What a new process of the container starts with (environment without `HOME` and `TERM`,
/// working directory, user).
pub fn remember(envp: &[String], workdir: &str, user: &str) {
    *ENV.lock().expect("requests mutex poisoned") = Some(Env {
        envp: envp.to_vec(),
        workdir: workdir.to_string(),
        user: user.to_string(),
    });
}

const O_WRONLY_CREATE_TRUNC: u64 = 1 | 0o100 | 0o1000;
const O_DIRECTORY: u64 = 0o200000;

/// The files of `dir` that match `pattern`, picked by Windows: the folder may be the temporary one
/// of the user, with tens of thousands of files, and is looked at every quarter of a second.
fn named(dir: &Path, pattern: &str) -> Vec<String> {
    let path = dir.join(pattern);
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut names = Vec::new();
    // SAFETY: NUL-terminated path and a structure of the level asked for; the search is closed.
    unsafe {
        let mut found: WIN32_FIND_DATAW = std::mem::zeroed();
        let search = FindFirstFileExW(
            path.as_ptr(),
            FindExInfoBasic,
            (&raw mut found).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            0,
        );
        if search == INVALID_HANDLE_VALUE {
            return names;
        }
        loop {
            let name = &found.cFileName;
            let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            names.push(String::from_utf16_lossy(&name[..end]));
            if FindNextFileW(search, &mut found) == 0 {
                break;
            }
        }
        FindClose(search);
    }
    names
}

/// Called by the control thread, which holds nothing here: does what `pause` or `unpause` asks.
pub fn freezer() {
    /// A process that has not held its threads by then is suspended whole, from outside.
    const PATIENCE: Duration = Duration::from_secs(2);
    let host = || crate::threads::port_host();
    let (ask, answer, want, done) = {
        let _p = host();
        let Some(id) = status::current_id() else {
            return;
        };
        let (ask, answer) = status::freezer_files(&status::ctl_dir(), id);
        let (want, done) = (ask.is_file(), answer.is_file());
        (ask, answer, want, done)
    };
    if want == done {
        return;
    }
    let start = Instant::now();
    let held = loop {
        {
            let _p = host();
            if !want {
                crate::tree::thaw();
                let _ = std::fs::remove_file(&answer);
                return;
            }
            let (held, all) = crate::tree::freeze();
            if all || start.elapsed() > PATIENCE || !ask.is_file() {
                break held;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let _p = host();
    let held: Vec<String> = held.iter().map(u32::to_string).collect();
    let tmp = answer.with_extension("tmp");
    if std::fs::write(&tmp, held.join(" ")).is_ok() {
        let _ = std::fs::rename(&tmp, &answer);
    }
}

/// Called by the control thread: starts a thread for each new request.
pub fn poll() {
    let Some(id) = status::current_id() else {
        return;
    };
    if let Some(p) = crate::resources::read_hosts(id) {
        files::etc::set_peers(p);
    }
    crate::pidns::poll();
    let dir = status::ctl_dir();
    let prefix = format!("elfo-op-{id}-");
    for name in named(&dir, &format!("{prefix}*.req")) {
        let Some(n) = name
            .strip_prefix(&prefix)
            .and_then(|n| n.strip_suffix(".req"))
        else {
            continue;
        };
        let base = dir.join(format!("{prefix}{n}"));
        let run = base.with_extension("run");
        if std::fs::rename(dir.join(&name), &run).is_err() {
            continue;
        }
        let answer = Answer::new();
        let _ = std::thread::Builder::new()
            .name("request".into())
            .stack_size(256 << 10)
            .spawn(move || {
                let _answer = answer;
                handle(&base, &run);
            });
    }
}

/// How many requests have no answer yet.
static UNANSWERED: AtomicUsize = AtomicUsize::new(0);

struct Answer;

impl Answer {
    fn new() -> Answer {
        UNANSWERED.fetch_add(1, SeqCst);
        Answer
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        UNANSWERED.fetch_sub(1, SeqCst);
    }
}

/// At the end of the container, with its other processes gone: whoever asked for an `exec` whose
/// command ended is still to be told how. Not longer than for the loader to leave in `stop`.
pub fn settle() {
    let limit = Instant::now() + Duration::from_secs(5);
    while UNANSWERED.load(SeqCst) != 0 && Instant::now() < limit {
        crate::threads::run_blocking(|| std::thread::sleep(Duration::from_millis(1)));
    }
}

fn handle(base: &Path, run: &Path) {
    let req: Value = std::fs::read_to_string(run)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    let _ = std::fs::remove_file(run);
    let code = match req["kind"].as_str().unwrap_or("") {
        // It forks: it takes the gate itself, around what comes before and after.
        "exec" => exec(&req, base),
        _ => {
            let _p = crate::threads::port_host();
            serve(&req, base)
        }
    };
    // The client of an `exec` detached from it: nobody reads its files, or clears them up.
    if base.with_extension(crate::engine::LEFT_MARK).exists() {
        for x in ["out", "err", "in", "size", crate::engine::LEFT_MARK] {
            let _ = std::fs::remove_file(base.with_extension(x));
        }
        return;
    }
    let tmp = base.with_extension("tmp");
    if std::fs::write(&tmp, code.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, base.with_extension("exit"));
    }
}

/// The requests that only look at the files (or change them): the answer goes to `.out`/`.err`.
/// A container that is not running is served by the caller itself, over the saved layer.
pub fn serve(req: &Value, base: &Path) -> i32 {
    let out = base.with_extension("out");
    let err = base.with_extension("err");
    match req["kind"].as_str().unwrap_or("") {
        "cp-out" => cp_out(req, &out, &err),
        "cp-in" => cp_in(req, base, &err),
        "diff" => diff(&out),
        "dump" => dump(&out),
        "top" => {
            let facts = crate::procpeer::answering(crate::top::facts);
            i32::from(std::fs::write(&out, facts.to_string()).is_err())
        }
        // Asked before a container is stopped from outside.
        "save" => {
            crate::oci_hooks::keep_rootfs();
            i32::from(!crate::layer::save())
        }
        k => fail(&err, &format!("unknown request: {k}")),
    }
}

fn fail(err: &Path, msg: &str) -> i32 {
    let _ = std::fs::write(err, format!("{msg}\n"));
    1
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn diff(out: &Path) -> i32 {
    let text: String = files::changes()
        .into_iter()
        .map(|(k, p)| format!("{k} {p}\n"))
        .collect();
    std::fs::write(out, text).map_or(1, |()| 0)
}

fn dump(out: &Path) -> i32 {
    crate::layer::write_all(out).map_or(1, |()| 0)
}

// ---- exec ----

fn exec(req: &Value, base: &Path) -> i32 {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };
    let gate = crate::threads::port_host();
    let (envp, workdir, user) = configured();
    let argv = strings(&req["argv"]);
    if argv.is_empty() {
        return fail(&base.with_extension("err"), "exec: no command");
    }
    let mut envp = envp;
    if req["tty"].as_bool().unwrap_or(false) {
        crate::loader::add_term(&mut envp);
    }
    for kv in strings(&req["env"]) {
        let key = kv.split('=').next().unwrap_or("").to_string();
        envp.retain(|e| e.split('=').next() != Some(key.as_str()));
        if kv.contains('=') {
            envp.push(kv);
        } else if let Some(v) = std::env::var_os(&key) {
            envp.push(format!("{key}={}", v.to_string_lossy()));
        }
    }
    let workdir = req["workdir"]
        .as_str()
        .filter(|w| !w.is_empty())
        .map_or(workdir, str::to_string);
    let user = req["user"]
        .as_str()
        .filter(|u| !u.is_empty())
        .map_or(user, str::to_string);
    let open = |ext: &str| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(base.with_extension(ext))
    };
    let (Ok(o), Ok(e)) = (open("out"), open("err")) else {
        return 1;
    };
    let (out_fd, err_fd) = (files::adopt(o, true), files::adopt(e, true));
    let tty = req["tty"].as_bool().unwrap_or(false);
    let remote = tty.then(|| crate::tty::Remote::open(base)).flatten();
    let stdin = if req["stdin"].as_bool().unwrap_or(false) && !tty {
        files::create_pipe(0).ok()
    } else {
        None
    };
    let mut h: HANDLE = std::ptr::null_mut();
    drop(gate);
    let pid = process::clone_hidden(&mut h);
    if pid == 0 {
        child(
            &argv,
            &envp,
            (&workdir, &user),
            stdin,
            (out_fd, err_fd),
            remote,
        );
    }
    let gate = crate::threads::port_host();
    if pid < 0 {
        files::close(out_fd as u64);
        files::close(err_fd as u64);
        drop(gate);
        if let Some(terminal) = remote {
            terminal.close();
        }
        return fail(
            &base.with_extension("err"),
            "exec: could not start the process",
        );
    }
    files::close(out_fd as u64);
    files::close(err_fd as u64);
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Some(terminal) = &remote {
        terminal.serve(base);
    }
    if let Some((r, w)) = stdin {
        files::close(r);
        // The client appends to `in` as its stdin delivers; `ineof` marks the end.
        let (base, done) = (base.to_path_buf(), done.clone());
        let _ = std::thread::Builder::new()
            .name("exec-stdin".into())
            .stack_size(256 << 10)
            .spawn(move || {
                let mut off = 0usize;
                loop {
                    let ended = base.with_extension("ineof").exists();
                    let data = std::fs::read(base.with_extension("in")).unwrap_or_default();
                    while off < data.len() {
                        let _p = crate::threads::port_host();
                        let n = files::write(w, &data[off..]);
                        if n <= 0 {
                            off = usize::MAX;
                            break;
                        }
                        off += n as usize;
                    }
                    if off == usize::MAX
                        || (ended && off >= data.len())
                        || done.load(std::sync::atomic::Ordering::Acquire)
                    {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                let _p = crate::threads::port_host();
                files::close(w);
            });
    }
    drop(gate);
    // SAFETY: handle of the child returned by the fork, only used by this thread.
    let code = unsafe {
        WaitForSingleObject(h, INFINITE);
        let mut code = 1;
        GetExitCodeProcess(h, &mut code);
        process::guest_exit_code(code)
    };
    let gate = crate::threads::port_host();
    process::settle(pid as u32);
    drop(gate);
    // SAFETY: as above, closed once.
    unsafe { CloseHandle(h) };
    done.store(true, std::sync::atomic::Ordering::Release);
    if let Some(terminal) = remote {
        terminal.close();
    }
    if req["detach"].as_bool().unwrap_or(false) {
        for x in ["out", "err", "exit"] {
            let _ = std::fs::remove_file(base.with_extension(x));
        }
    }
    code
}

fn child(
    argv: &[String],
    envp: &[String],
    (workdir, user): (&str, &str),
    stdin: Option<(u64, u64)>,
    (out, err): (i64, i64),
    terminal: Option<crate::tty::Remote>,
) -> ! {
    crate::threads::register_main();
    // As runc: a session of its own, whose terminal is the one of `-t`.
    crate::tree::new_session();
    match stdin {
        Some((r, w)) => {
            files::dup2(r, 0);
            files::close(r);
            // The write end stays with the parent: otherwise the child never sees the end of the input.
            files::close(w);
        }
        None => {
            if let Ok(null) = u64::try_from(files::open_at(ops::AT_FDCWD, "/dev/null", 2, 0)) {
                files::dup2(null, 0);
                files::close(null);
            }
        }
    }
    files::dup2(out as u64, 1);
    files::dup2(err as u64, 2);
    files::close(out as u64);
    files::close(err as u64);
    if let Some(terminal) = terminal {
        terminal.take();
    }
    become_process(workdir, user);
    let mut envp = envp.to_vec();
    crate::loader::add_home(&mut envp);
    let program = crate::loader::find_program(&argv[0], &envp).and_then(|path| {
        let mut a = argv.to_vec();
        a[0].clone_from(&path);
        crate::exec::program(path, a, envp.clone())
            .map_err(|e| format!("could not run {}: errno {}", argv[0], -e))
    });
    match program {
        Ok(p) => crate::loader::replace(p),
        Err(e) => {
            files::write(2, format!("exec: {e}\n").as_bytes());
            process::exit(127)
        }
    }
}

/// Gives a forked process the user and the folder of a new process of the container; ends it,
/// with the words and the code of Docker, when it cannot have them.
fn become_process(workdir: &str, user: &str) {
    let say = |code: u64, m: String| -> ! {
        files::write(2, format!("{m}\n").as_bytes());
        process::exit(code)
    };
    if let Err(e) = crate::cred::define_user(user) {
        say(126, format!("exec: {e}"));
    }
    // The container's sets, not what the main process kept of them.
    crate::caps::init();
    if !workdir.is_empty()
        && let Err(e) = ops::chdir(workdir)
    {
        // runc's words; the code is the one moby picks from them.
        let (code, why) = match -e {
            ENOENT => (127, "no such file or directory".to_string()),
            ENOTDIR => (127, "not a directory".to_string()),
            EACCES => (126, "permission denied".to_string()),
            n => (126, format!("errno {n}")),
        };
        say(
            code,
            format!(
                "OCI runtime exec failed: exec failed: unable to start container process: \
                 chdir to cwd (\"{workdir}\") set in config.json failed: {why}: unknown"
            ),
        );
    }
}

/// In the forked process of a health check: it runs as the container was configured, whatever
/// its main process has changed since. Returns the environment of the check.
pub fn probe_process() -> Vec<String> {
    let (mut envp, workdir, user) = configured();
    become_process(&workdir, &user);
    crate::loader::add_home(&mut envp);
    envp
}

fn configured() -> (Vec<String>, String, String) {
    let g = ENV.lock().expect("requests mutex poisoned");
    match g.as_ref() {
        Some(e) => (e.envp.clone(), e.workdir.clone(), e.user.clone()),
        None => (Vec::new(), String::new(), String::new()),
    }
}

// ---- cp ----

/// Entries of a guest directory.
fn list(path: &str) -> Vec<String> {
    let fd = files::open_at(ops::AT_FDCWD, path, O_DIRECTORY, 0);
    if fd < 0 {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut buf = vec![0u8; 16 << 10];
    loop {
        let n = files::getdents64(fd as u64, &mut buf);
        if n <= 0 {
            break;
        }
        let mut off = 0usize;
        while off < n as usize {
            let reclen = u16::from_le_bytes([buf[off + 16], buf[off + 17]]) as usize;
            let raw = &buf[off + 19..off + reclen];
            let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            let name = String::from_utf8_lossy(&raw[..end]).to_string();
            if name != "." && name != ".." {
                names.push(name);
            }
            off += reclen;
        }
    }
    files::close(fd as u64);
    names
}

type Archive = tar::Stream<BufWriter<Unhurried>>;

/// The `left` bytes of an open file of the container; zeros if it was cut short meanwhile.
struct Content {
    fd: u64,
    left: u64,
}

impl Read for Content {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.left.min(buf.len() as u64) as usize;
        if n == 0 {
            return Ok(0);
        }
        let got = match files::read(self.fd, &mut buf[..n]) {
            0 => {
                buf[..n].fill(0);
                n
            }
            r => usize::try_from(r).map_err(|_| io::Error::other(format!("errno {}", -r)))?,
        };
        self.left -= got as u64;
        Ok(got)
    }
}

impl Drop for Content {
    fn drop(&mut self) {
        files::close(self.fd);
    }
}

fn walk(path: &str, name: &str, w: &mut Archive) -> Result<(), String> {
    let written = |r: io::Result<()>| r.map_err(|e| format!("{path}: {e}"));
    let st =
        ops::stat_at(ops::AT_FDCWD, path, false).map_err(|e| format!("{path}: errno {}", -e))?;
    let mode = st.mode & 0o7777;
    match st.mode & files::S_IFMT {
        files::S_IFDIR => {
            written(w.write(
                &tar::Item {
                    path: format!("{name}/"),
                    kind: tar::DIR,
                    mode,
                    uid: st.uid,
                    gid: st.gid,
                    ..tar::Item::default()
                },
                0,
                io::empty(),
            ))?;
            for n in list(path) {
                walk(
                    &format!("{}/{n}", path.trim_end_matches('/')),
                    &format!("{name}/{n}"),
                    w,
                )?;
            }
        }
        files::S_IFLNK => {
            let target =
                ops::readlink(ops::AT_FDCWD, path).map_err(|e| format!("{path}: errno {}", -e))?;
            written(w.write(
                &tar::Item {
                    path: name.to_string(),
                    kind: tar::LINK,
                    mode,
                    uid: st.uid,
                    gid: st.gid,
                    target,
                    data: Vec::new(),
                },
                0,
                io::empty(),
            ))?;
        }
        _ => {
            let file = tar::Item {
                path: name.to_string(),
                kind: tar::FILE,
                mode,
                uid: st.uid,
                gid: st.gid,
                ..tar::Item::default()
            };
            // The files of /proc say 0, and are small.
            if st.size == 0 {
                let data = files::read_everything(ops::AT_FDCWD, path)
                    .map_err(|e| format!("{path}: errno {}", -e))?;
                return written(w.write(&file, data.len() as u64, data.as_slice()));
            }
            let fd = files::open_at(ops::AT_FDCWD, path, 0, 0);
            if fd < 0 {
                return Err(format!("{path}: errno {}", -fd));
            }
            let content = Content {
                fd: fd as u64,
                left: st.size,
            };
            let content = BufReader::with_capacity(PIECE, content);
            written(w.write(&file, st.size, content))?;
        }
    }
    Ok(())
}

fn cp_out(req: &Value, out: &Path, err: &Path) -> i32 {
    let path = req["path"].as_str().unwrap_or("/");
    let trimmed = path.trim_end_matches('/');
    let trimmed = if trimmed.is_empty() { "/" } else { trimmed };
    // `dir/.` copies the contents, as Docker does: the name of the root is then empty.
    let (path, root) = match trimmed.strip_suffix("/.") {
        Some(p) => (p.to_string(), String::new()),
        None => (
            trimmed.to_string(),
            trimmed.rsplit('/').next().unwrap_or("").to_string(),
        ),
    };
    let Ok(file) = File::create(out) else {
        return 1;
    };
    let mut w: Archive = tar::Stream::new(BufWriter::with_capacity(PIECE, Unhurried(file)));
    let r = if root.is_empty() {
        let dir = if path.is_empty() { "/" } else { &path };
        list(dir)
            .into_iter()
            .try_for_each(|n| walk(&format!("{}/{n}", dir.trim_end_matches('/')), &n, &mut w))
    } else {
        walk(&path, &root, &mut w)
    };
    match r {
        Ok(()) => w.close().and_then(|mut f| f.flush()).map_or(1, |()| 0),
        Err(e) => fail(
            err,
            &format!("Could not find the file {path} in container: {e}"),
        ),
    }
}

fn make_dirs(path: &str) {
    let mut cur = String::new();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        cur.push('/');
        cur.push_str(part);
        let _ = ops::mkdir(ops::AT_FDCWD, &cur, 0o755);
    }
}

fn cp_in(req: &Value, base: &Path, err: &Path) -> i32 {
    let sent = base.with_extension("in");
    let done = crate::layer::in_place(&sent, |bytes| put_in(req, bytes, err));
    let _ = std::fs::remove_file(&sent);
    done.unwrap_or_else(|| fail(err, "no data to copy"))
}

fn put_in(req: &Value, bytes: &[u8], err: &Path) -> i32 {
    let dest = req["path"].as_str().unwrap_or("/");
    let src_name = req["name"].as_str().unwrap_or("");
    let items = match tar::entries(bytes) {
        Ok(i) => i,
        Err(e) => return fail(err, &e),
    };
    let dest_is_dir = ops::stat_at(ops::AT_FDCWD, dest, true).is_ok_and(|s| s.is_dir());
    // Where the root of the copy lands: inside an existing directory, or under the new name.
    let (parent, new_root) = if dest_is_dir || src_name.is_empty() {
        (dest.trim_end_matches('/').to_string(), None)
    } else {
        let d = dest.trim_end_matches('/');
        match d.rsplit_once('/') {
            Some((p, n)) => (p.to_string(), Some(n.to_string())),
            None => (String::new(), Some(d.to_string())),
        }
    };
    make_dirs(&parent);
    for (it, data) in items {
        let data = match &data {
            tar::Data::At(r) => &bytes[r.clone()],
            tar::Data::Own(v) => v,
        };
        let rel = it.path.trim_end_matches('/');
        let rel = match (&new_root, rel.split_once('/')) {
            (Some(n), Some((first, rest))) if first == src_name => format!("{n}/{rest}"),
            (Some(n), None) if rel == src_name => n.clone(),
            _ => rel.to_string(),
        };
        let target = format!("{parent}/{rel}");
        match it.kind {
            tar::DIR => {
                make_dirs(&target);
            }
            tar::LINK => {
                let _ = ops::remove(ops::AT_FDCWD, &target, false);
                if let Err(e) = ops::symlink(&it.target, ops::AT_FDCWD, &target) {
                    return fail(err, &format!("{target}: errno {}", -e));
                }
            }
            _ => {
                if let Some((d, _)) = target.rsplit_once('/') {
                    make_dirs(d);
                }
                // Docker replaces what is there with a new file; a mount point stays (EBUSY).
                if ops::remove(ops::AT_FDCWD, &target, false) == Err(-EBUSY) {
                    return fail(err, &format!("{target}: device or resource busy"));
                }
                let fd = files::open_at(
                    ops::AT_FDCWD,
                    &target,
                    O_WRONLY_CREATE_TRUNC,
                    it.mode & 0o7777,
                );
                if fd < 0 {
                    return fail(err, &format!("{target}: errno {}", -fd));
                }
                let mut off = 0;
                while off < data.len() {
                    let n = files::write(fd as u64, &data[off..]);
                    if n <= 0 {
                        break;
                    }
                    off += n as usize;
                }
                files::close(fd as u64);
            }
        }
    }
    0
}
