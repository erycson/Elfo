//! Python 3.12 do Alpine (fixtures/alpine-py, musl dinâmico com módulos nativos em .so).
//! Gerado por fixtures/alpine-py/fetch.py. Se o binário não existir, cada teste avisa e passa.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

const PY_ENV: [(&str, &str); 2] = [("ELFO_ROOT", "fixtures/alpine-py"), ("PYTHONHOME", "/usr")];

fn python() -> Option<PathBuf> {
    let p = fixture("alpine-py/usr/bin/python3.12");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("pulando: rode fixtures/alpine-py/fetch.py para baixar o python");
        None
    }
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn imprime_aritmetica() {
    let Some(py) = python() else { return };
    let out = run_loader(&py, &["-c", "print(1+1)"], &PY_ENV);
    assert_eq!(stdout(&out), "2\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn modulos_nativos_e_stdlib_funcionam() {
    let Some(py) = python() else { return };
    let codigo = "import json,re,zlib,hashlib,sqlite3,decimal,math\n\
        print(json.dumps({'a': [1, 2]}))\n\
        print(re.sub('o', '0', 'foo'))\n\
        print(zlib.crc32(b'abc'))\n\
        print(hashlib.sha256(b'elfo').hexdigest()[:16])\n\
        print(sqlite3.connect(':memory:').execute('select 6*7').fetchone()[0])\n\
        print(decimal.Decimal('0.1') + decimal.Decimal('0.2'))\n\
        print(round(math.pi, 4))\n";
    let out = run_loader(&py, &["-c", codigo], &PY_ENV);
    let esperado = "{\"a\": [1, 2]}\nf00\n891568578\nf6cf96cf6bd160cd\n42\n0.3\n3.1416\n";
    assert_eq!(stdout(&out), esperado, "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn escreve_arquivo_no_disco_do_host() {
    let Some(py) = python() else { return };
    let alvo = fixture("alpine-py/teste-escrita-python.txt");
    let codigo = "open('/teste-escrita-python.txt', 'w').write('ola do python\\n')";
    let out = run_loader(&py, &["-c", codigo], &PY_ENV);
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    let conteudo = std::fs::read_to_string(&alvo).unwrap_or_default();
    let _ = std::fs::remove_file(&alvo);
    assert_eq!(conteudo, "ola do python\n", "{}", describe(&out));
}
