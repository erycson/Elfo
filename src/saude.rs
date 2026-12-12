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

    fn reinicia(self, codigo: i32, ja: u32) -> bool {
        match self {
            Reinicio::Nunca => false,
            Reinicio::Sempre => true,
            Reinicio::EmFalha(max) => codigo != 0 && max.is_none_or(|m| ja < m),
        }
    }
}

/// O contêiner de fora: roda `loader run ...` e o refaz conforme a política. Espera de 100 ms
/// que dobra até 1 min, e volta a 100 ms depois de 10 s no ar, como o Docker.
pub fn supervisiona(args: &[String], politica: Reinicio) -> i32 {
    let Ok(exe) = std::env::current_exe() else {
        return 1;
    };
    let (mut espera, mut vezes) = (Duration::from_millis(100), 0u32);
    loop {
        let t = Instant::now();
        let codigo = Command::new(&exe)
            .arg("run")
            .args(args)
            .env(VAR_SUPERVISIONADO, "1")
            .status()
            .map_or(1, |s| s.code().unwrap_or(1));
        if !politica.reinicia(codigo, vezes) {
            return codigo;
        }
        if t.elapsed() > Duration::from_secs(10) {
            espera = Duration::from_millis(100);
        }
        eprintln!("[loader] contêiner saiu com {codigo}; reiniciando");
        std::thread::sleep(espera);
        espera = (espera * 2).min(Duration::from_secs(60));
        vezes += 1;
    }
}

pub const VAR_SUPERVISIONADO: &str = "ELFO_SUPERVISIONADO";

static PENDENTE: Mutex<Option<(Saude, Vec<String>)>> = Mutex::new(None);

/// Guarda o teste e o ambiente do contêiner; `inicia` o liga quando o programa começa.
pub fn prepara(saude: Option<Saude>, envp: &[String]) {
    *PENDENTE.lock().expect("mutex de saude envenenado") = saude.map(|s| (s, envp.to_vec()));
}

/// Liga o monitor, se houver teste. Chamado com o loader já pronto para o fork.
pub fn inicia() {
    let Some((s, envp)) = PENDENTE.lock().expect("mutex de saude envenenado").take() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("saude".into())
        .stack_size(256 << 10)
        .spawn(move || monitora(&s, &envp));
}

fn monitora(s: &Saude, envp: &[String]) {
    let comeco = Instant::now();
    let mut falhas = 0u32;
    loop {
        std::thread::sleep(s.intervalo);
        if executa(s, envp) {
            falhas = 0;
        } else if comeco.elapsed() >= s.inicio {
            falhas += 1;
            if falhas >= s.tentativas {
                eprintln!(
                    "[loader] healthcheck falhou {falhas} vezes seguidas: contêiner unhealthy, derrubando"
                );
                derruba();
                return;
            }
        }
    }
}

/// Roda o teste num processo do contêiner. Sucesso é saída 0 dentro do prazo.
fn executa(s: &Saude, envp: &[String]) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
    };
    let mut h = std::ptr::null_mut();
    match processo::clone_oculto(&mut h) {
        0 => filho(&s.teste, envp),
        r if r < 0 => false,
        _ => {
            let ms = u32::try_from(s.tempo.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: handle do filho devolvido pelo fork, só desta thread.
            unsafe {
                let ok = WaitForSingleObject(h, ms) == WAIT_OBJECT_0;
                let mut codigo = 1;
                if ok {
                    GetExitCodeProcess(h, &mut codigo);
                } else {
                    TerminateProcess(h, 1);
                    WaitForSingleObject(h, 5000);
                }
                CloseHandle(h);
                ok && processo::saiu_bem(codigo)
            }
        }
    }
}

/// No filho do fork: troca o processo pelo programa do teste.
fn filho(teste: &[String], envp: &[String]) -> ! {
    crate::threads::registra_principal();
    let programa = teste
        .first()
        .ok_or(-2)
        .and_then(|p| crate::loader::acha_programa(p, envp).map_err(|_| -2))
        .and_then(|caminho| {
            let mut argv = teste.to_vec();
            argv[0].clone_from(&caminho);
            crate::exec::programa(caminho, argv, envp.to_vec())
        });
    match programa {
        Ok(p) => crate::loader::substituir(p),
        Err(_) => processo::sair(127),
    }
}

/// SIGKILL em todos, o init por último: o contêiner sai com 137.
fn derruba() {
    let tudo = crate::arvore::pids();
    for p in tudo.iter().rev() {
        crate::arvore::kill(crate::arvore::virt(*p) as i32, crate::sinais::SIGKILL);
    }
    std::thread::sleep(Duration::from_secs(2));
    // Quem sobrou: o processo inteiro sai.
    // SAFETY: encerra o processo.
    unsafe { windows_sys::Win32::System::Threading::ExitProcess(137) };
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
        assert!(Reinicio::Sempre.reinicia(0, 9));
        assert!(!Reinicio::Nunca.reinicia(1, 0));
        assert!(Reinicio::EmFalha(Some(2)).reinicia(1, 1));
        assert!(!Reinicio::EmFalha(Some(2)).reinicia(1, 2));
        assert!(!Reinicio::EmFalha(None).reinicia(0, 0));
        assert_eq!(
            Reinicio::parse("on-failure:3"),
            Ok(Reinicio::EmFalha(Some(3)))
        );
    }
}
