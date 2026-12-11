//! loader: executa um ELF x86-64 estático do Linux dentro do Windows (modo usuário).
//! Uso: `loader <programa> [argumentos...]`. Ativa o trace com `LOADER_TRACE=1`.

mod alu;
mod arvore;
mod elf;
mod exec;
mod files;
mod fsemu;
mod futex;
mod image;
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

use std::env;
use std::path::Path;
use std::process::exit;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(program) = args.first() else {
        eprintln!("uso: loader <programa-elf-estatico> [argumentos...]");
        exit(2);
    };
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
    let Err(e) = loader::run(Path::new(program), &args);
    eprintln!("[loader] {e}");
    exit(1);
}
