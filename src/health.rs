//! HEALTHCHECK and restart policy, as in Docker.
//!
//! The test runs inside the container (like `docker exec`): a hidden process is born by fork
//! from the container, sees the same RAM, ports and volumes, runs the command and
//! hands over the exit code and output. Consecutive failures, after the start period, take the
//! container down with SIGKILL (137). The `restart` policy (`supervise`) does the restarting.

use crate::process;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub struct Health {
    /// What to run (already without `CMD` / `CMD-SHELL`).
    pub test: Vec<String>,
    pub interval: Duration,
    pub time: Duration,
    pub start: Duration,
    /// Time between checks during the start period, until the first success.
    pub start_interval: Duration,
    pub attempts: u32,
    /// `HEALTHCHECK NONE`, `--no-healthcheck`: recorded as `["NONE"]`, nothing runs.
    pub off: bool,
}

impl Health {
    /// A check with nothing but its test set. As in Docker, a zero means "not set": it is
    /// inherited from the image, else the default applies when the check runs.
    pub fn new(test: Vec<String>) -> Health {
        Health {
            test,
            interval: Duration::ZERO,
            time: Duration::ZERO,
            start: Duration::ZERO,
            start_interval: Duration::ZERO,
            attempts: 0,
            off: false,
        }
    }

    /// Whether there is a test to run.
    pub fn runs(&self) -> bool {
        !self.off && !self.test.is_empty()
    }

    /// Fills what this check does not set from the image's.
    pub fn inherit(&mut self, image: &Health) {
        if self.test.is_empty() && !self.off {
            self.test.clone_from(&image.test);
            self.off = image.off;
        }
        for (own, from) in [
            (&mut self.interval, image.interval),
            (&mut self.time, image.time),
            (&mut self.start, image.start),
            (&mut self.start_interval, image.start_interval),
        ] {
            if own.is_zero() {
                *own = from;
            }
        }
        if self.attempts == 0 {
            self.attempts = image.attempts;
        }
    }

    /// Docker's defaults for what is not set: 30 s, 30 s, 5 s in the start period, 3 attempts.
    fn with_defaults(&self) -> Health {
        let mut s = self.clone();
        s.inherit(&Health {
            interval: Duration::from_secs(30),
            time: Duration::from_secs(30),
            start_interval: Duration::from_secs(5),
            attempts: 3,
            ..Health::new(Vec::new())
        });
        s
    }

    /// `Healthcheck` as the image config and inspect give it: only what is set, durations in
    /// nanoseconds.
    pub fn json(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        let test = self.listed();
        if !test.is_empty() {
            m.insert("Test".into(), test.into());
        }
        for (key, d) in [
            ("Interval", self.interval),
            ("Timeout", self.time),
            ("StartPeriod", self.start),
            ("StartInterval", self.start_interval),
        ] {
            if !d.is_zero() {
                m.insert(key.into(), (d.as_nanos() as u64).into());
            }
        }
        if self.attempts > 0 {
            m.insert("Retries".into(), self.attempts.into());
        }
        m.into()
    }

    /// The `Test` list of the image config and of inspect: a shell command is `CMD-SHELL`.
    pub fn listed(&self) -> Vec<String> {
        if self.off {
            return vec!["NONE".to_string()];
        }
        match self.test.as_slice() {
            [] => Vec::new(),
            [sh, c, text] if sh == "/bin/sh" && c == "-c" => {
                vec!["CMD-SHELL".to_string(), text.clone()]
            }
            test => [&["CMD".to_string()], test].concat(),
        }
    }

    /// `["CMD", ...]`, `["CMD-SHELL", "text"]` or text (shell). `None` for `NONE`.
    pub fn test_of(list: &[String]) -> Result<Option<Vec<String>>, String> {
        match list.first().map(String::as_str) {
            None => Ok(None),
            Some("NONE") => Ok(None),
            Some("CMD") if list.len() > 1 => Ok(Some(list[1..].to_vec())),
            Some("CMD-SHELL") if list.len() == 2 => Ok(Some(vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                list[1].clone(),
            ])),
            _ => Err(format!("invalid healthcheck.test: {list:?}")),
        }
    }
}

/// `30s`, `1m30s`, `500ms`, `1.5h`, or just a number (seconds). Empty or `0` is zero.
pub fn duration(t: &str) -> Result<Duration, String> {
    let bad = || format!("invalid duration: {t}");
    if let Ok(n) = t.parse::<f64>() {
        return if n >= 0.0 {
            Ok(Duration::from_secs_f64(n))
        } else {
            Err(bad())
        };
    }
    let mut total = 0f64;
    let mut rest = t.trim();
    if rest.is_empty() {
        return Err(bad());
    }
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .ok_or_else(bad)?;
        let n: f64 = rest[..end].parse().map_err(|_| bad())?;
        let u = rest[end..]
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .map_or(rest.len(), |i| end + i);
        let por = match &rest[end..u] {
            "ns" => 1e-9,
            "us" | "µs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return Err(bad()),
        };
        total += n * por;
        rest = &rest[u..];
    }
    Ok(Duration::from_secs_f64(total))
}

/// Compose's `restart`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    #[default]
    Never,
    /// `always` and `unless-stopped`.
    Always,
    /// `on-failure[:max]`.
    InFail(Option<u32>),
}

impl Restart {
    pub fn parse(t: &str) -> Result<Restart, String> {
        match t {
            "no" | "none" | "" => Ok(Restart::Never),
            "always" | "unless-stopped" => Ok(Restart::Always),
            "on-failure" => Ok(Restart::InFail(None)),
            _ => t
                .strip_prefix("on-failure:")
                .and_then(|n| n.parse().ok())
                .map(|n| Restart::InFail(Some(n)))
                .ok_or_else(|| format!("restart: {t} not supported")),
        }
    }

    fn restarts(self, code: i32, already: u32) -> bool {
        match self {
            Restart::Never => false,
            Restart::Always => true,
            Restart::InFail(max) => code != 0 && max.is_none_or(|m| already < m),
        }
    }
}

/// `deploy.restart_policy.delay` and `window`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Pacing {
    /// Time between attempts, instead of the doubling one.
    pub delay: Option<Duration>,
    /// A run that lasts this long succeeded: the attempts of `max_attempts` start again.
    pub window: Option<Duration>,
}

impl Pacing {
    /// The wait before the next attempt, and the attempts already counted. `last` is the wait
    /// used before the run that has just ended (zero at the first one) and `up` how long it ran.
    fn next(self, last: Duration, up: Duration, mut times: u32) -> (Duration, u32) {
        if self.window.is_some_and(|w| !w.is_zero() && up >= w) {
            times = 0;
        }
        let first = Duration::from_millis(100);
        let wait = self.delay.unwrap_or_else(|| {
            if last.is_zero() || up > Duration::from_secs(10) {
                first
            } else {
                (last * 2).min(Duration::from_secs(60))
            }
        });
        (wait, times)
    }
}

/// Ctrl+C / close in the supervisor mean "stop": the container goes away and does not come back.
static STOPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "system" fn console_handler(_: u32) -> i32 {
    STOPPED.store(true, std::sync::atomic::Ordering::SeqCst);
    1
}

/// The outer container process: runs `elfo run ...` and remakes it as the policy says. Waits
/// 100 ms, doubling up to 1 min, and back to 100 ms after 10 s up, as Docker does.
pub fn supervise(args: &[String], policy: Restart, pacing: Pacing) -> i32 {
    use std::os::windows::process::CommandExt;
    use std::sync::atomic::Ordering::SeqCst;
    use windows_sys::Win32::System::Console::GetConsoleCP;
    use windows_sys::Win32::System::Threading::DETACHED_PROCESS;
    let Ok(exe) = std::env::current_exe() else {
        return 1;
    };
    // SAFETY: the handler only sets a flag.
    unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(console_handler), 1) };
    let id = crate::status::current_id();
    let (mut wait, mut times) = (Duration::ZERO, 0u32);
    // What a container that was stopped before its first run ends with.
    let mut last = crate::status::KILLED;
    let mut again = false;
    // All of them, for `inspect`: `times` starts again after a good run.
    let mut restarts = 0u32;
    loop {
        let t = Instant::now();
        let name = id.and_then(|i| crate::status::get(i, "name"));
        if let Some(name) = name.filter(|n| crate::containers::exists(n)) {
            crate::containers::set(&name, "error", "");
            crate::containers::unset(&name, "oom");
        }
        let mut command = Command::new(&exe);
        command.arg("run").args(args).env(VAR_SUPERVISED, "1");
        command.env(crate::process::VAR_AWAITED, "1");
        // Those who asked for the start follow its first run.
        if std::mem::replace(&mut again, true) {
            command.env_remove(crate::attach::VAR_AWAITED);
        }
        // Of a process with no console (a detached container) a child gets a new one, with a
        // conhost.exe and perhaps a window; when that console fails or is closed, Windows ends
        // the child with STATUS_CONTROL_C_EXIT, before its program or in the middle of it.
        // SAFETY: no preconditions.
        if unsafe { GetConsoleCP() } == 0 {
            command.creation_flags(DETACHED_PROCESS);
        }
        // The name it has now: it may have been renamed since it started.
        if std::env::var_os("ELFO_NAME").is_some()
            && let Some(name) = id.and_then(|i| crate::status::get(i, "name"))
        {
            command.env("ELFO_NAME", name);
        }
        if STOPPED.load(SeqCst) {
            return last;
        }
        let Some(started) = crate::status::start_run(id, crate::status::CHILD, &mut command) else {
            return last;
        };
        let code = match started {
            Ok(mut c) => {
                let code = c.wait().map_or(1, |s| s.code().unwrap_or(1));
                process::end_of_run(code as u32, id.is_none_or(crate::status::is_up))
            }
            Err(_) => 1,
        };
        last = code;
        let stopped =
            STOPPED.load(SeqCst) || id.is_some_and(|i| crate::status::get(i, "stopped").is_some());
        let (next, counted) = pacing.next(wait, t.elapsed(), times);
        (wait, times) = (next, counted);
        // As Docker, a policy does not retry a container that never started.
        if times == 0
            && !stopped
            && let Some(id) = id
            && let Some(name) = crate::status::get(id, "name")
            && crate::containers::exists(&name)
        {
            // A loader that ended on the way (killed, out of memory) had no time to say why.
            if crate::status::get(id, "announced").is_none() {
                crate::containers::ended_early(&name, code);
            }
            if let Some(e) = crate::containers::start_error(&crate::containers::read(&name)) {
                return if code < 0 {
                    crate::containers::start_status(&e)
                } else {
                    code
                };
            }
        }
        if stopped || !policy.restarts(code, times) {
            return code;
        }
        if let Some(i) = id {
            crate::status::run_ended(i, code);
            crate::status::set(i, "restarted", "1");
        }
        eprintln!("[loader] container exited with {code}; restarting");
        // In steps, so a `stop` does not wait a long delay out.
        let until = Instant::now() + wait;
        while Instant::now() < until {
            std::thread::sleep((until - Instant::now()).min(Duration::from_millis(100)));
            if STOPPED.load(SeqCst)
                || id.is_some_and(|i| crate::status::get(i, "stopped").is_some())
            {
                return code;
            }
        }
        if let Some(i) = id {
            crate::status::unset(i, "died");
        }
        times += 1;
        restarts += 1;
        let name = id.and_then(|i| crate::status::get(i, "name"));
        if let Some(name) = name.filter(|n| crate::containers::exists(n)) {
            crate::containers::set(&name, "restarts", &restarts.to_string());
        }
    }
}

pub const VAR_SUPERVISED: &str = "ELFO_SUPERVISED";

static PENDING: Mutex<Option<(Health, bool)>> = Mutex::new(None);

/// Holds the container's test and environment; `start` turns it on when the program starts.
/// `kill_when_unhealthy`: there is a restart policy to bring the container back.
pub fn prepare(
    health: Option<Health>,
    envp: &[String],
    kill_when_unhealthy: bool,
    workdir: &str,
    user: &str,
) {
    crate::requests::remember(envp, workdir, user);
    *PENDING.lock().expect("health mutex poisoned") = health.map(|s| (s, kill_when_unhealthy));
}

/// Starts the health monitor (if there is a test) and the control thread (`docker stop`).
/// Called with the loader ready to fork.
pub fn start() {
    let pending = PENDING.lock().expect("health mutex poisoned").take();
    if crate::status::current_id().is_some() {
        let _ = std::thread::Builder::new()
            .name("control".into())
            .stack_size(128 << 10)
            .spawn(control);
    }
    if let Some((s, kill)) = pending {
        let _ = std::thread::Builder::new()
            .name("health".into())
            .stack_size(256 << 10)
            .spawn(move || monitor(&s, kill));
    }
}

/// `docker stop` and `docker kill -s` leave a file; pid 1 alone gets the signal (without a handler
/// it drops it, as on Linux, and `stop` kills after the grace period).
fn control() {
    let watch = crate::status::DirWatch::new(&crate::status::ctl_dir());
    const PAUSE: Duration = Duration::from_secs(5);
    let (mut saved, mut pause) = (Instant::now(), PAUSE);
    loop {
        watch.wait(Duration::from_millis(250));
        crate::requests::freezer();
        let _p = crate::threads::port_host();
        if saved.elapsed() >= pause {
            let start = Instant::now();
            crate::layer::autosave();
            saved = Instant::now();
            // Large files are not written over and over while they change.
            pause = PAUSE.max(start.elapsed() * 10);
        }
        deliver(&crate::status::take_signals());
        crate::requests::poll();
        if let Some(id) = crate::status::current_id() {
            crate::limits::reload(&crate::status::ctl_dir().join(format!("elfo-limits-{id}")));
        }
    }
}

/// What `kill` and `stop` sent, in order.
fn deliver(signals: &[u32]) {
    use crate::signals::{SIGCONT, SIGKILL, SIGSTOP};
    for (i, &signal) in signals.iter().enumerate() {
        if signal == SIGKILL {
            crate::tree::teardown();
        }
        // A stop that was already undone would freeze this thread with what undid it unread.
        if signal == SIGSTOP
            && signals[i + 1..]
                .iter()
                .any(|&s| s == SIGCONT || s == SIGKILL)
        {
            continue;
        }
        crate::tree::container_signal(signal);
    }
}

/// Probes kept in `State.Health.Log`, and bytes kept of the output of each, as Docker does.
const LOG_ENTRIES: usize = 5;
const LOG_OUTPUT: usize = 4096;

/// What one probe did.
struct Probe {
    /// Exit 0 within the time limit.
    ok: bool,
    /// -1 for a timeout or a failed fork.
    code: i32,
    /// Standard output and error together.
    output: String,
}

/// The first bytes of the output, marked with `...` when there was more.
fn clipped(bytes: &[u8]) -> String {
    let kept = &bytes[..bytes.len().min(LOG_OUTPUT)];
    let mark = if bytes.len() > LOG_OUTPUT { "..." } else { "" };
    format!("{}{mark}", String::from_utf8_lossy(kept))
}

fn now_text() -> String {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    crate::engine::rfc3339_nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
}

fn monitor(s: &Health, kill: bool) {
    let s = &s.with_defaults();
    let begin = Instant::now();
    let mut failures = 0u32;
    let mut healthy = false;
    let mut log = Vec::new();
    {
        let _p = crate::threads::port_host();
        crate::status::write_health("starting", 0, 0, "[]");
    }
    loop {
        let starting = !healthy && begin.elapsed() < s.start;
        std::thread::sleep(if starting {
            s.start_interval
        } else {
            s.interval
        });
        // As Docker: no test runs in a paused container.
        let paused = {
            let _p = crate::threads::port_host();
            crate::status::current_id().is_some_and(|id| crate::status::get(id, "paused").is_some())
        };
        if paused {
            continue;
        }
        let started = {
            let _p = crate::threads::port_host();
            now_text()
        };
        let Probe { ok, code, output } = run_check(s);
        if ok {
            failures = 0;
            healthy = true;
        } else if begin.elapsed() >= s.start || healthy {
            failures += 1;
        }
        let status = if failures >= s.attempts {
            "unhealthy"
        } else if healthy {
            "healthy"
        } else {
            "starting"
        };
        {
            let _p = crate::threads::port_host();
            log.push(serde_json::json!({
                "Start": started,
                "End": now_text(),
                "ExitCode": code,
                "Output": output,
            }));
            if log.len() > LOG_ENTRIES {
                log.remove(0);
            }
            let text = serde_json::to_string(&log).unwrap_or_default();
            crate::status::write_health(status, failures, code, &text);
        }
        // Docker only marks it; with a restart policy the container is killed so it comes back.
        if status == "unhealthy" && kill {
            {
                let _p = crate::threads::port_host();
                // Standard error has a lock of its own too.
                eprintln!(
                    "[loader] unhealthy after {failures} failed checks: killing the container"
                );
                kill_all();
            }
            std::thread::sleep(Duration::from_secs(2));
            // SAFETY: ends the process.
            unsafe { windows_sys::Win32::System::Threading::ExitProcess(137) };
        }
    }
}

/// Runs the test in a process of the container, its output going to a file.
fn run_check(s: &Health) -> Probe {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
    };
    let failed = |output: &str| Probe {
        ok: false,
        code: -1,
        output: output.to_string(),
    };
    let gate = crate::threads::port_host();
    let id = crate::status::current_id().unwrap_or_else(std::process::id);
    let path = crate::status::ctl_dir().join(format!("elfo-probe-{id}"));
    let _ = std::fs::remove_file(&path);
    // Appended to: the test and the processes it starts share it.
    let out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()
        .map(|f| crate::files::adopt(f, true));
    drop(gate);
    let mut h = std::ptr::null_mut();
    let forked = process::clone_hidden(&mut h);
    if forked == 0 {
        child(&s.test, out);
    }
    let gate = crate::threads::port_host();
    if let Some(fd) = out {
        crate::files::close(fd as u64);
    }
    if forked < 0 {
        return failed("could not start the health check process");
    }
    drop(gate);
    let ms = u32::try_from(s.time.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: handle of the child returned by the fork, only used by this thread.
    let (done, code) = unsafe {
        let done = WaitForSingleObject(h, ms) == WAIT_OBJECT_0;
        let mut code = 1;
        if done {
            GetExitCodeProcess(h, &mut code);
        } else {
            TerminateProcess(h, 1);
            WaitForSingleObject(h, 5000);
        }
        CloseHandle(h);
        (done, code)
    };
    let _p = crate::threads::port_host();
    let mut bytes = Vec::new();
    if let Ok(f) = std::fs::File::open(&path) {
        use std::io::Read;
        // One byte more than is kept tells that there was more.
        let _ = f.take(LOG_OUTPUT as u64 + 1).read_to_end(&mut bytes);
    }
    let _ = std::fs::remove_file(&path);
    if !done {
        let limit = s.time.as_secs_f64();
        return failed(&format!("Health check exceeded timeout ({limit}s)"));
    }
    Probe {
        ok: process::exited_ok(code),
        code: process::guest_exit_code(code),
        output: clipped(&bytes),
    }
}

/// In the forked child: the output goes to the monitor's file, then it becomes the test.
fn child(test: &[String], out: Option<i64>) -> ! {
    crate::threads::register_main();
    if let Ok(null) = u64::try_from(crate::files::open_at(
        crate::files::ops::AT_FDCWD,
        "/dev/null",
        2,
        0,
    )) {
        let out = out.and_then(|fd| u64::try_from(fd).ok()).unwrap_or(null);
        crate::files::only_stdio([null, out, out]);
    }
    // After the output is in place: what keeps the check from starting is its result.
    let envp = crate::requests::probe_process();
    let program = test
        .first()
        .ok_or(-2)
        .and_then(|p| crate::loader::find_program(p, &envp).map_err(|_| -2))
        .and_then(|path| {
            let mut argv = test.to_vec();
            argv[0].clone_from(&path);
            crate::exec::program(path, argv, envp.clone())
        });
    match program {
        Ok(p) => crate::loader::replace(p),
        Err(_) => {
            let name = test.first().map_or("", String::as_str);
            let text = format!("exec: \"{name}\": executable file not found or not runnable\n");
            crate::files::write(2, text.as_bytes());
            process::exit(127)
        }
    }
}

/// SIGKILL for every process of the container, the init last. The loader's own, so the init is
/// not spared.
fn kill_all() {
    let me = std::process::id();
    for &p in crate::tree::pids().iter().rev() {
        let info = crate::signals::Info::new(crate::signals::SIGKILL, 0, me);
        crate::tree::send_signal(p, info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(duration("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(duration("1m30s"), Ok(Duration::from_secs(90)));
        assert_eq!(duration("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(duration("1.5s"), Ok(Duration::from_millis(1500)));
        assert_eq!(duration("2"), Ok(Duration::from_secs(2)));
        assert!(duration("10x").is_err());
        assert!(duration("").is_err());
    }

    #[test]
    fn tests_and_policies() {
        let t = |v: &[&str]| Health::test_of(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(t(&["NONE"]), Ok(None));
        assert_eq!(
            t(&["CMD", "a", "b"]),
            Ok(Some(vec!["a".into(), "b".into()]))
        );
        assert_eq!(
            t(&["CMD-SHELL", "x y"]),
            Ok(Some(vec!["/bin/sh".into(), "-c".into(), "x y".into()]))
        );
        assert!(t(&["XX", "a"]).is_err());
        let s = Duration::from_secs;
        let ms = Duration::from_millis;
        let none = Pacing::default();
        assert_eq!(none.next(Duration::ZERO, s(1), 0), (ms(100), 0));
        assert_eq!(none.next(ms(100), s(1), 1), (ms(200), 1));
        assert_eq!(none.next(ms(800), s(11), 4), (ms(100), 4));
        let paced = Pacing {
            delay: Some(s(3)),
            window: Some(s(5)),
        };
        assert_eq!(paced.next(s(3), s(1), 2), (s(3), 2));
        assert_eq!(paced.next(s(3), s(6), 2), (s(3), 0));
        assert!(Restart::Always.restarts(0, 9));
        assert!(!Restart::Never.restarts(1, 0));
        assert!(Restart::InFail(Some(2)).restarts(1, 1));
        assert!(!Restart::InFail(Some(2)).restarts(1, 2));
        assert!(!Restart::InFail(None).restarts(0, 0));
        assert_eq!(Restart::parse("on-failure:3"), Ok(Restart::InFail(Some(3))));
    }
}
