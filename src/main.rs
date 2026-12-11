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
mod image;
mod imagem;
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
mod sinais;
mod sites;
mod stack;
mod sys;
mod sysv;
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
        eprintln!("uso: loader <programa> [args...] | build <rootfs> <manifesto> -o <imagem> | run <imagem> [args...]");
        exit(2);
    };
    // `build` e `run` são subcomandos só quando o primeiro argumento não é um arquivo.
    if program == "build" && !Path::new(program).is_file() {
        exit(comando_build(&args[1..]));
    }
    let imagem = if program == "run" && !Path::new(program).is_file() {
        let Some(caminho) = args.get(1) else {
            eprintln!("uso: loader run <imagem> [args...]");
            exit(2);
        };
        match imagem::le(Path::new(caminho)) {
            Ok(i) => Some(i),
            Err(e) => {
                eprintln!("[loader] {e}");
                exit(1);
            }
        }
    } else {
        None
    };
    if let Some(m) = imagem.as_ref().map(|i| &i.manifesto)
        && env::var_os(sandbox::VAR_CHILD).is_none()
    {
        for a in &m.avisos {
            eprintln!("[loader] aviso: {a}");
        }
    }
    if let Some(m) = imagem.as_ref().map(|i| &i.manifesto)
        && env::var_os(sandbox::VAR_CHILD).is_none()
        && (m.memoria.is_some() || m.processos.is_some())
    {
        // Os limites do manifesto valem pelo Job Object: o loader se relança dentro dele.
        // SAFETY: ainda só há uma thread, antes de qualquer trabalho do loader.
        unsafe {
            if let Some(b) = m.memoria {
                env::set_var(sandbox::VAR_MEMORIA, b.to_string());
            }
            if let Some(n) = m.processos {
                env::set_var(sandbox::VAR_PROCESSOS, n.to_string());
            }
            if env::var_os(sandbox::VAR_SANDBOX).is_none() {
                env::set_var(sandbox::VAR_SANDBOX, "1");
            }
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
        Some(img) => loader::run_imagem(img, &args[2..]),
        None => loader::run(Path::new(program), &args),
    };
    eprintln!("[loader] {e}");
    exit(1);
}

/// `build <rootfs> <manifesto> -o <saida>`.
fn comando_build(a: &[String]) -> i32 {
    let [rootfs, manifesto, o, saida] = a else {
        eprintln!("uso: loader build <rootfs> <manifesto> -o <imagem>");
        return 2;
    };
    if o != "-o" {
        eprintln!("uso: loader build <rootfs> <manifesto> -o <imagem>");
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
