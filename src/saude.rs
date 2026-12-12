//! HEALTHCHECK e política de reinício, como no Docker.
//!
//! O teste roda dentro do contêiner (como `docker exec`): um processo escondido nasce por fork
//! do contêiner, vê a mesma RAM, as mesmas portas e os mesmos volumes, executa o comando e
//! entrega o código de saída. Falhas seguidas, depois do período de partida, derrubam o
//! contêiner com SIGKILL (137). Quem reinicia é a política `restart` (`supervisiona`).

use crate::processo;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub struct Saude {
    /// O que executar (já sem `CMD` / `CMD-SHELL`).
    pub teste: Vec<String>,
    pub intervalo: Duration,
    pub tempo: Duration,
    pub inicio: Duration,
    pub tentativas: u32,
}

impl Saude {
    /// Padrões do Docker: 30 s, 30 s, sem período de partida, 3 tentativas.
    pub fn novo(teste: Vec<String>) -> Saude {
        Saude {
            teste,
            intervalo: Duration::from_secs(30),
            tempo: Duration::from_secs(30),
            inicio: Duration::ZERO,
            tentativas: 3,
        }
    }

    /// `["CMD", ...]`, `["CMD-SHELL", "texto"]` ou texto (shell). `None` para `NONE`.
    pub fn teste_de(lista: &[String]) -> Result<Option<Vec<String>>, String> {
        match lista.first().map(String::as_str) {
            None => Ok(None),
            Some("NONE") => Ok(None),
            Some("CMD") if lista.len() > 1 => Ok(Some(lista[1..].to_vec())),
            Some("CMD-SHELL") if lista.len() == 2 => Ok(Some(vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                lista[1].clone(),
            ])),
            _ => Err(format!("healthcheck.test invalido: {lista:?}")),
        }
    }
}

/// `30s`, `1m30s`, `500ms`, `1.5h`, ou só um número (segundos). Vazio ou `0` vale zero.
pub fn duracao(t: &str) -> Result<Duration, String> {
    let ruim = || format!("duracao invalida: {t}");
    if let Ok(n) = t.parse::<f64>() {
        return if n >= 0.0 {
            Ok(Duration::from_secs_f64(n))
        } else {
            Err(ruim())
        };
    }
    let mut total = 0f64;
    let mut resto = t.trim();
    if resto.is_empty() {
        return Err(ruim());
    }
    while !resto.is_empty() {
        let fim = resto
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .ok_or_else(ruim)?;
        let n: f64 = resto[..fim].parse().map_err(|_| ruim())?;
        let u = resto[fim..]
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .map_or(resto.len(), |i| fim + i);
        let por = match &resto[fim..u] {
            "ns" => 1e-9,
            "us" | "µs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return Err(ruim()),
        };
        total += n * por;
        resto = &resto[u..];
    }
    Ok(Duration::from_secs_f64(total))
}

/// `restart` do Compose.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Reinicio {
    #[default]
    Nunca,
    /// `always` e `unless-stopped`.
    Sempre,
    /// `on-failure[:max]`.
    EmFalha(Option<u32>),
}

impl Reinicio {
    pub fn parse(t: &str) -> Result<Reinicio, String> {
        match t {
            "no" | "none" | "" => Ok(Reinicio::Nunca),
            "always" | "unless-stopped" => Ok(Reinicio::Sempre),
            "on-failure" => Ok(Reinicio::EmFalha(None)),
            _ => t
                .strip_prefix("on-failure:")
                .and_then(|n| n.parse().ok())
                .map(|n| Reinicio::EmFalha(Some(n)))
                .ok_or_else(|| format!("restart: {t} nao suportado")),
        }
    }

    fn restarts(self, codigo: i32, ja: u32) -> bool {
        match self {
            Reinicio::Nunca => false,
            Reinicio::Sempre => true,
            Reinicio::EmFalha(max) => codigo != 0 && max.is_none_or(|m| ja < m),
        }
    }
}

/// Ctrl+C / close in the supervisor mean "stop": the container goes away and does not come back.
static STOPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "system" fn console_handler(_: u32) -> i32 {
    STOPPED.store(true, std::sync::atomic::Ordering::SeqCst);
    1
}

/// The outer container process: runs `loader run ...` and remakes it as the policy says. Waits
/// 100 ms, doubling up to 1 min, and back to 100 ms after 10 s up, as Docker does.
pub fn supervise(args: &[String], policy: Reinicio) -> i32 {
    use std::sync::atomic::Ordering::SeqCst;
    let Ok(exe) = std::env::current_exe() else {
        return 1;
    };
    // SAFETY: the handler only sets a flag.
    unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(console_handler), 1) };
    let id = crate::status::current_id();
    let (mut wait, mut times) = (Duration::from_millis(100), 0u32);
    loop {
        let t = Instant::now();
        let spawned = Command::new(&exe)
            .arg("run")
            .args(args)
            .env(VAR_SUPERVISIONADO, "1")
            .spawn();
        let code = match spawned {
            Ok(mut c) => {
                if let Some(id) = id {
                    crate::status::set(id, "child", &c.id().to_string());
                }
                c.wait().map_or(1, |s| s.code().unwrap_or(1))
            }
            Err(_) => 1,
        };
        let stopped =
            STOPPED.load(SeqCst) || id.is_some_and(|i| crate::status::get(i, "stopped").is_some());
        if stopped || !policy.restarts(code, times) {
            return code;
        }
        if t.elapsed() > Duration::from_secs(10) {
            wait = Duration::from_millis(100);
        }
        eprintln!("[loader] container exited with {code}; restarting");
        std::thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_secs(60));
        times += 1;
    }
}

pub const VAR_SUPERVISIONADO: &str = "ELFO_SUPERVISIONADO";

static PENDENTE: Mutex<Option<(Saude, Vec<String>, bool)>> = Mutex::new(None);

/// Guarda o teste e o ambiente do contêiner; `inicia` o liga quando o programa começa.
/// `kill_when_unhealthy`: there is a restart policy to bring the container back.
pub fn prepara(saude: Option<Saude>, envp: &[String], kill_when_unhealthy: bool) {
    *PENDENTE.lock().expect("mutex de saude envenenado") =
        saude.map(|s| (s, envp.to_vec(), kill_when_unhealthy));
}

/// Starts the health monitor (if there is a test) and the control thread (`docker stop`).
/// Called with the loader ready to fork.
pub fn start() {
    let pending = PENDENTE.lock().expect("health mutex poisoned").take();
    if crate::status::current_id().is_some() {
        let _ = std::thread::Builder::new()
            .name("control".into())
            .stack_size(128 << 10)
            .spawn(control);
    }
    if let Some((s, envp, kill)) = pending {
        let _ = std::thread::Builder::new()
            .name("health".into())
            .stack_size(256 << 10)
            .spawn(move || monitor(&s, &envp, kill));
    }
}

/// `docker stop` leaves a file; the init process gets SIGTERM (it may ignore it, as on Linux,
/// and then the stopper kills after the grace period).
fn control() {
    loop {
        std::thread::sleep(Duration::from_millis(250));
        if crate::status::take_term() {
            signal_all(crate::sinais::SIGTERM);
        }
    }
}

fn monitor(s: &Saude, envp: &[String], kill: bool) {
    let begin = Instant::now();
    let mut failures = 0u32;
    let mut healthy = false;
    crate::status::write_health("starting", 0, 0);
    loop {
        std::thread::sleep(s.intervalo);
        let (ok, code) = run_check(s, envp);
        if ok {
            failures = 0;
            healthy = true;
        } else if begin.elapsed() >= s.inicio || healthy {
            failures += 1;
        }
        let status = if failures >= s.tentativas {
            "unhealthy"
        } else if healthy {
            "healthy"
        } else {
            "starting"
        };
        crate::status::write_health(status, failures, code);
        // Docker only marks it; with a restart policy the container is killed so it comes back.
        if status == "unhealthy" && kill {
            eprintln!("[loader] unhealthy after {failures} failed checks: killing the container");
            signal_all(crate::sinais::SIGKILL);
            std::thread::sleep(Duration::from_secs(2));
            // SAFETY: ends the process.
            unsafe { windows_sys::Win32::System::Threading::ExitProcess(137) };
        }
    }
}

/// Runs the test in a process of the container. Success is exit 0 within the time limit.
/// The code is -1 for a timeout or a failed fork.
fn run_check(s: &Saude, envp: &[String]) -> (bool, i32) {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
    };
    let mut h = std::ptr::null_mut();
    match processo::clone_hidden(&mut h) {
        0 => child(&s.teste, envp),
        r if r < 0 => (false, -1),
        _ => {
            let ms = u32::try_from(s.tempo.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: handle of the child returned by the fork, only used by this thread.
            unsafe {
                let done = WaitForSingleObject(h, ms) == WAIT_OBJECT_0;
                let mut code = 1;
                if done {
                    GetExitCodeProcess(h, &mut code);
                } else {
                    TerminateProcess(h, 1);
                    WaitForSingleObject(h, 5000);
                }
                CloseHandle(h);
                let guest = processo::guest_exit_code(code);
                (
                    done && processo::exited_ok(code),
                    if done { guest } else { -1 },
                )
            }
        }
    }
}

/// In the forked child: silence the output (as `docker exec` does not show it) and become the test.
fn child(test: &[String], envp: &[String]) -> ! {
    crate::threads::registra_principal();
    if let Ok(null) = u64::try_from(crate::files::open_at(
        crate::files::ops::AT_FDCWD,
        "/dev/null",
        2,
        0,
    )) {
        for fd in 0..3 {
            crate::files::dup2(null, fd);
        }
    }
    let program = test
        .first()
        .ok_or(-2)
        .and_then(|p| crate::loader::acha_programa(p, envp).map_err(|_| -2))
        .and_then(|path| {
            let mut argv = test.to_vec();
            argv[0].clone_from(&path);
            crate::exec::program(path, argv, envp.to_vec())
        });
    match program {
        Ok(p) => crate::loader::substituir(p),
        Err(_) => processo::sair(127),
    }
}

/// A signal for every process of the container, the init last.
fn signal_all(signal: u32) {
    let all = crate::arvore::pids();
    for p in all.iter().rev() {
        crate::arvore::kill(crate::arvore::virt(*p) as i32, signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duracoes() {
        assert_eq!(duracao("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(duracao("1m30s"), Ok(Duration::from_secs(90)));
        assert_eq!(duracao("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(duracao("1.5s"), Ok(Duration::from_millis(1500)));
        assert_eq!(duracao("2"), Ok(Duration::from_secs(2)));
        assert!(duracao("10x").is_err());
        assert!(duracao("").is_err());
    }

    #[test]
    fn testes_e_politicas() {
        let t = |v: &[&str]| Saude::teste_de(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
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
        assert!(Reinicio::Sempre.restarts(0, 9));
        assert!(!Reinicio::Nunca.restarts(1, 0));
        assert!(Reinicio::EmFalha(Some(2)).restarts(1, 1));
        assert!(!Reinicio::EmFalha(Some(2)).restarts(1, 2));
        assert!(!Reinicio::EmFalha(None).restarts(0, 0));
        assert_eq!(
            Reinicio::parse("on-failure:3"),
            Ok(Reinicio::EmFalha(Some(3)))
        );
    }
}
