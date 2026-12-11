//! loader: executa um ELF x86-64 estático do Linux dentro do Windows (modo usuário).
//! Uso: `loader <programa> [argumentos...]`. Ativa o trace com `LOADER_TRACE=1`.

mod alu;
mod elf;
mod files;
mod fsemu;
mod image;
mod loader;
mod mem;
mod mm;
mod procfs;
mod regs;
mod rewrite;
mod sites;
mod stack;
mod sys;
mod trace;
mod veh;

use std::env;
use std::path::Path;
use std::process::exit;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(program) = args.first() else {
        eprintln!("uso: loader <programa-elf-estatico> [argumentos...]");
        exit(2);
    };
    if env::var_os("LOADER_TRACE").is_some() {
        trace::enable();
    }
    // `run` só retorna em erro (Ok carrega Infallible), então o único caso é Err.
    let Err(e) = loader::run(Path::new(program), &args);
    eprintln!("[loader] {e}");
    exit(1);
}
