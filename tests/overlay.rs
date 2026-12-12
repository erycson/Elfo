//! Camada de nomes sobreposta: o arquivo novo de um volume com cache só chega ao disco quando é
//! preciso. Os testes olham a pasta do host de fora, enquanto o convidado roda.

#[allow(dead_code)]
mod common;
use common::{describe, fixture};
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const LOADER: &str = env!("CARGO_BIN_EXE_loader");

struct Environment {
    tmp: PathBuf,
    img: PathBuf,
}

fn prepare(name: &str, cache: &str) -> Environment {
    let tmp = std::env::temp_dir().join(format!("elfo-sobre-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(rootfs.join("bin")).unwrap();
    fs::copy(fixture("musl/overlay"), rootfs.join("bin/app")).unwrap();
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
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(LOADER);
        c.arg("run")
            .arg(&self.img)
            .arg("-f")
            .arg(self.tmp.join("run.yml"))
            .args(args);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn start(&self, args: &[&str]) -> Child {
        self.command(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn data(&self) -> PathBuf {
        self.tmp.join("dados")
    }

    /// Nomes na pasta de dados, sem a do log do cache.
    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.data())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != ".elfo")
            .collect();
        v.sort();
        v
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.tmp);
    }
}

fn ok(o: &Output) {
    assert_eq!(o.status.code(), Some(0), "{}", describe(o));
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("ok"),
        "{}",
        describe(o)
    );
}

/// Espera `cond` com o processo ainda rodando; devolve se a condição valeu antes da saída.
fn wait(c: &mut Child, until: Duration, cond: impl Fn() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < until {
        if cond() {
            return c.try_wait().unwrap().is_none();
        }
        if c.try_wait().unwrap().is_some() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn deleted_temporary_never_reaches_disk() {
    let a = prepare("temp", "8MB");
    let mut c = a.start(&["temp", "/dados"]);
    let dir = a.data();
    // Enquanto o convidado segura o arquivo (400 ms), a pasta do host não ganha nada.
    let t = Instant::now();
    let mut seen = false;
    while c.try_wait().unwrap().is_none() && t.elapsed() < Duration::from_secs(30) {
        if dir.join("a.tmp").exists() {
            seen = true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let o = c.wait_with_output().unwrap();
    ok(&o);
    assert!(!seen, "o temporario apareceu no disco");
    assert!(a.names().is_empty(), "{:?}", a.names());
}

#[test]
fn surviving_file_reaches_disk_on_exit_with_mode() {
    let a = prepare("fica", "8MB");
    ok(&a.run(&["fica", "/dados"]));
    assert_eq!(fs::read(a.data().join("a.tmp")).unwrap(), b"ola");
    // O modo 0640 sobrevive: outra execução o confere.
    ok(&a.run(&["confere", "/dados"]));
}

#[test]
fn mode_and_size_hold_before_and_after_flush() {
    let a = prepare("stat", "8MB");
    ok(&a.run(&["stat", "/dados"]));
}

#[test]
fn age_carries_file_to_disk_with_live_process() {
    let a = prepare("idade", "8MB");
    let mut c = a.start(&["idade", "/dados"]);
    let p = a.data().join("a.tmp");
    // 1 s de idade mais o passo da thread do cache; o convidado dorme 2,2 s.
    assert!(
        wait(&mut c, Duration::from_millis(2100), || p.exists()),
        "o arquivo nao chegou ao disco com o processo vivo"
    );
    let o = c.wait_with_output().unwrap();
    ok(&o);
    assert_eq!(fs::read(&p).unwrap(), b"abc");
}

#[test]
fn fsync_writes_immediately() {
    let a = prepare("fsync", "8MB");
    let mut c = a.start(&["fsync", "/dados"]);
    let p = a.data().join("a.tmp");
    assert!(
        wait(&mut c, Duration::from_millis(900), || {
            fs::read(&p).is_ok_and(|d| d == b"dur")
        }),
        "fsync nao levou o arquivo ao disco"
    );
    ok(&c.wait_with_output().unwrap());
}

#[test]
fn descriptors_stay_correct_after_flush() {
    let a = prepare("pos", "8MB");
    ok(&a.run(&["pos", "/dados"]));
    assert_eq!(fs::read(a.data().join("a.tmp")).unwrap(), b"abcdef");
}

#[test]
fn batch_write_does_not_move_the_descriptor_position() {
    let a = prepare("posicao", "8MB");
    fs::write(a.data().join("a.tmp"), "hello").unwrap();
    ok(&a.run(&["posicao", "/dados"]));
    assert_eq!(fs::read(a.data().join("a.tmp")).unwrap(), b"XYZlo!");
}

#[test]
fn path_operations_flush_first_and_stay_correct() {
    let a = prepare("caminho", "8MB");
    ok(&a.run(&["caminho", "/dados"]));
    assert_eq!(fs::read(a.data().join("b.txt")).unwrap(), b"12ab");
    assert_eq!(a.names(), ["b.txt"]);
}

#[test]
fn descriptor_sent_by_scm_rights_carries_file_to_disk() {
    let a = prepare("scm", "8MB");
    ok(&a.run(&["scm", "/dados"]));
    assert_eq!(fs::read(a.data().join("a.tmp")).unwrap(), b"oXY");
}

#[test]
fn rename_in_layer_and_over_disk_file() {
    let a = prepare("rename", "8MB");
    fs::write(a.data().join("existente.txt"), "velho").unwrap();
    ok(&a.run(&["renomeia", "/dados"]));
    assert_eq!(fs::read(a.data().join("b.txt")).unwrap(), b"dados");
    assert_eq!(fs::read(a.data().join("existente.txt")).unwrap(), b"novo");
    assert_eq!(a.names(), ["b.txt", "existente.txt"]);
}

#[test]
fn excl_trunc_append_and_unlink_with_open_descriptor() {
    let a = prepare("excl", "8MB");
    ok(&a.run(&["excl", "/dados"]));
    assert!(a.names().is_empty(), "{:?}", a.names());
}

#[test]
fn dir_with_new_file_lists_and_is_not_removed() {
    let a = prepare("dir", "8MB");
    ok(&a.run(&["dir", "/dados"]));
    assert!(a.names().is_empty(), "{:?}", a.names());
    let b = prepare("lista", "8MB");
    ok(&b.run(&["lista", "/dados"]));
    assert_eq!(fs::read(b.data().join("a.tmp")).unwrap(), b"l");
}

#[test]
fn mmap_writes_the_whole_file() {
    let a = prepare("mmap", "8MB");
    ok(&a.run(&["mmap", "/dados"]));
    let d = fs::read(a.data().join("a.tmp")).unwrap();
    assert_eq!(d.len(), 4096);
    assert!(d.starts_with(b"mapeado\0"));
}

#[test]
fn fork_carries_file_to_disk_and_child_sees_it() {
    let a = prepare("fork", "8MB");
    ok(&a.run(&["fork", "/dados"]));
    assert_eq!(fs::read(a.data().join("a.tmp")).unwrap(), b"pai-filho");
}

#[test]
fn volume_without_cache_stays_direct() {
    let a = prepare("direto", "direct");
    let mut c = a.start(&["temp", "/dados"]);
    let p = a.data().join("a.tmp");
    assert!(
        wait(&mut c, Duration::from_millis(350), || p.exists()),
        "sem cache o arquivo tem de existir no disco logo"
    );
    ok(&c.wait_with_output().unwrap());
}

#[test]
fn many_temporaries() {
    let a = prepare("muitos", "8MB");
    let o = a.run(&["muitos", "/dados", "500"]);
    ok(&o);
    assert!(a.names().is_empty(), "{:?}", a.names());
}
