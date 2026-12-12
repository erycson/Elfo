//! loader: executa um ELF x86-64 estático do Linux dentro do Windows (modo usuário).
//! Uso: `loader <programa> [argumentos...]`. Ativa o trace com `LOADER_TRACE=1`.

mod alu;
mod arvore;
mod compose;
mod elf;
mod exec;
mod files;
mod fsemu;
mod futex;
mod hostfs;
mod image;
mod imagem;
mod json;
mod loader;
mod mem;
mod mm;
mod processo;
mod procfs;
mod ram;
mod regs;
mod rewrite;
mod sandbox;
mod section;
mod sha256;
mod sinais;
mod sites;
mod stack;
mod sys;
mod sysv;
mod tar;
mod threads;
mod trace;
mod veh;
mod vizinhos;
mod yaml;

use std::env;
use std::path::Path;
use std::process::exit;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(program) = args.first() else {
        eprintln!(
            "uso: loader <programa> [args...] | build <rootfs> <compose.yml> -o <imagem> | run <imagem> [-f compose.yml] [args...]"
        );
        exit(2);
    };
    // `build` e `run` são subcomandos só quando o primeiro argumento não é um arquivo.
    if program == "build" && !Path::new(program).is_file() {
        exit(comando_build(&args[1..]));
    }
    let imagem = if program == "run" && !Path::new(program).is_file() {
        match prepara_imagem(&args[1..]) {
            Ok(i) => Some(i),
            Err(e) => {
                eprintln!("[loader] {e}");
                exit(1);
            }
        }
    } else {
        None
    };
    if let Some((_, m, _)) = imagem.as_ref() {
        for a in &m.avisos {
            eprintln!("[loader] aviso: {a}");
        }
    }
    if sandbox::pedido() {
        match sandbox::executar_filho() {
            Ok(codigo) => exit(codigo as i32),
            Err(e) => {
                eprintln!("[loader] {e}");
                exit(1);
            }
        }
    }
    if env::var_os("LOADER_TRACE").is_some() {
        trace::enable();
    }
    // `run` só retorna em erro (Ok carrega Infallible), então o único caso é Err.
    let Err(e) = match &imagem {
        Some((img, m, extra)) => loader::run_imagem(img, m, extra),
        None => loader::run(Path::new(program), &args),
    };
    eprintln!("[loader] {e}");
    exit(1);
}

/// `build <rootfs> <manifesto> -o <saida>`.
fn comando_build(a: &[String]) -> i32 {
    let [rootfs, manifesto, o, saida] = a else {
        eprintln!("uso: loader build <rootfs> <compose.yml> -o <imagem>");
        return 2;
    };
    if o != "-o" {
        eprintln!("uso: loader build <rootfs> <compose.yml> -o <imagem>");
        return 2;
    }
    let feito = std::fs::read_to_string(manifesto)
        .map_err(|e| format!("{manifesto}: {e}"))
        .and_then(|texto| imagem::build(Path::new(rootfs), &texto, Path::new(saida)));
    match feito {
        Ok(n) => {
            eprintln!("[loader] imagem {saida}: {n} entradas");
            0
        }
        Err(e) => {
            eprintln!("[loader] {e}");
            1
        }
    }
}

/// `run`: no AppContainer o pai só prepara o isolamento e o filho recebe a imagem por memória;
/// nos demais modos a imagem é lida aqui mesmo. Só volta no processo que vai rodar o convidado.
fn prepara_imagem(
    a: &[String],
) -> Result<(imagem::Imagem, compose::Manifesto, Vec<String>), String> {
    // O filho do AppContainer: a imagem e o Compose vieram pelas seções herdadas.
    if let Some((e, bytes)) = sandbox::inicia_filho_ac()? {
        return imagem::prepara_de(&e, Some(bytes));
    }
    let e = imagem::Entrada::analisa(a)?;
    if sandbox::eh_filho() {
        return imagem::prepara_de(&e, None);
    }
    let compose = e.compose()?;
    // Os limites do manifesto valem pelo Job Object.
    // SAFETY: ainda só há uma thread, antes de qualquer trabalho do loader.
    unsafe {
        if let Some(b) = compose.as_ref().and_then(|c| c.memoria) {
            env::set_var(sandbox::VAR_MEMORIA, b.to_string());
        }
        if let Some(n) = compose.as_ref().and_then(|c| c.processos) {
            env::set_var(sandbox::VAR_PROCESSOS, n.to_string());
        }
    }
    match sandbox::modo_da_imagem() {
        sandbox::Modo::AppContainer => match sandbox::executar_appcontainer(&e, compose.as_ref()) {
            Ok(codigo) => exit(codigo as i32),
            Err(m) => Err(m),
        },
        sandbox::Modo::Job => {
            // SAFETY: ainda só há uma thread.
            unsafe { env::set_var(sandbox::VAR_SANDBOX, "1") };
            imagem::prepara_de(&e, None)
        }
        sandbox::Modo::Nenhum => imagem::prepara_de(&e, None),
    }
}
