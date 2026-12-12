//! Cache de escrita de volume (extensão Elfo): gravação em lote, coerência, recuperação depois
//! de a execução morrer sem drenar, e o log fora da listagem.

#[allow(dead_code)]
mod common;
use common::{describe, fixture};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const LOADER: &str = env!("CARGO_BIN_EXE_loader");

struct Environment {
    tmp: PathBuf,
    img: PathBuf,
}

fn prepare(name: &str, cache: &str) -> Environment {
    let tmp = std::env::temp_dir().join(format!("elfo-cache-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(rootfs.join("bin")).unwrap();
    fs::copy(fixture("musl/cache"), rootfs.join("bin/app")).unwrap();
    fs::create_dir_all(tmp.join("dados")).unwrap();
    let build = tmp.join("build.yml");
    fs::write(&build, "services:\n  app:\n    entrypoint: /bin/app\n").unwrap();
    let img = tmp.join("app.tar");
    let b = Command::new(LOADER)
        .arg("build")
        .arg(&rootfs)
        .arg(&build)
        .arg("-o")
        .arg(&img)
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    fs::write(
        tmp.join("run.yml"),
        format!(
            "services:\n  app:\n    image: app.tar\n    volumes:\n      - source: '{}'\n        \
             target: /dados\n        type: bind\n        cache: {cache}\n",
            tmp.join("dados").display()
        ),
    )
    .unwrap();
    Environment { tmp, img }
}

impl Environment {
    fn run(&self, args: &[&str]) -> Output {
        Command::new(LOADER)
            .arg("run")
            .arg(&self.img)
            .arg("-f")
            .arg(self.tmp.join("run.yml"))
            .args(args)
            .output()
            .unwrap()
    }

    fn data(&self) -> PathBuf {
        self.tmp.join("dados")
    }
}

fn expected(n: usize) -> Vec<u8> {
    (0..n)
        .flat_map(|i| std::iter::repeat_n(b'a' + (i % 26) as u8, 1000))
        .collect()
}

fn read(p: &Path) -> Vec<u8> {
    fs::read(p).unwrap()
}

#[test]
fn batch_write_leaves_the_log_empty() {
    let a = prepare("lote", "8MB");
    let o = a.run(&["grava", "/dados/x.bin", "300"]);
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    assert_eq!(read(&a.data().join("x.bin")), expected(300));
    assert!(a.data().join(".elfo/cache.bin").exists());
    // Uma partida depois de um encerramento normal não tem o que recuperar.
    let o = a.run(&["grava", "/dados/y.bin", "1"]);
    assert!(
        !String::from_utf8_lossy(&o.stderr).contains("recuperados"),
        "{}",
        describe(&o)
    );
    let _ = fs::remove_dir_all(&a.tmp);
}

#[test]
fn coherence_with_read_stat_rename_truncate_and_fsync() {
    let a = prepare("coer", "8MB");
    let o = a.run(&["coerencia", "/dados"]);
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("coerente"),
        "{}",
        describe(&o)
    );
    assert_eq!(read(&a.data().join("m49.txt")).len(), 100);
    let _ = fs::remove_dir_all(&a.tmp);
}

#[test]
fn recovers_what_the_dead_run_did_not_flush() {
    let a = prepare("morte", "8MB");
    // O arquivo já existe no disco: um novo, ainda só na RAM, se perderia com a morte.
    fs::write(a.data().join("z.bin"), "").unwrap();
    let o = a.run(&["grava", "/dados/z.bin", "200", "mata"]);
    assert_ne!(o.status.code(), Some(0), "{}", describe(&o));
    // Morreu antes de drenar: o destino está incompleto.
    let before = fs::metadata(a.data().join("z.bin")).map_or(0, |m| m.len());
    assert!(before < 200_000, "tamanho antes: {before}");
    // A execução seguinte reaplica o log ao montar o volume.
    let o = a.run(&["lista", "/dados"]);
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("registros recuperados"),
        "{}",
        describe(&o)
    );
    assert_eq!(read(&a.data().join("z.bin")), expected(200));
    let _ = fs::remove_dir_all(&a.tmp);
}

#[test]
fn log_is_not_listed_and_ram_does_not_recover() {
    let a = prepare("lista", "8MB");
    fs::write(a.data().join("visivel.txt"), "x").unwrap();
    let o = a.run(&["lista", "/dados"]);
    let s = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        s.contains("visivel.txt") && !s.contains(".elfo"),
        "{}",
        describe(&o)
    );
    let _ = fs::remove_dir_all(&a.tmp);

    let r = prepare("ram", "{size: 8MB, storage: ram}");
    let o = r.run(&["grava", "/dados/r.bin", "10", "mata"]);
    assert_ne!(o.status.code(), Some(0), "{}", describe(&o));
    let o = r.run(&["lista", "/dados"]);
    assert!(
        !String::from_utf8_lossy(&o.stderr).contains("recuperados"),
        "{}",
        describe(&o)
    );
    assert!(!r.data().join(".elfo").exists());
    let _ = fs::remove_dir_all(&r.tmp);
}

#[test]
fn second_loader_on_same_cache_fails_with_clear_error() {
    let a = prepare("excl", "8MB");
    // Segura o log aberto sem compartilhamento, como um loader vivo faria.
    fs::create_dir_all(a.data().join(".elfo")).unwrap();
    let stuck = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(a.data().join(".elfo/cache.bin"))
            .unwrap()
    };
    let o = a.run(&["lista", "/dados"]);
    assert_ne!(o.status.code(), Some(0), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("outro loader"),
        "{}",
        describe(&o)
    );
    drop(stuck);
    let _ = fs::remove_dir_all(&a.tmp);
}
