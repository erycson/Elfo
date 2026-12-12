//! Cache de escrita de volume (extensão Elfo): gravação em lote, coerência, recuperação depois
//! de a execução morrer sem drenar, e o log fora da listagem.

#[allow(dead_code)]
mod common;
use common::{describe, fixture};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const LOADER: &str = env!("CARGO_BIN_EXE_loader");

struct Ambiente {
    tmp: PathBuf,
    img: PathBuf,
}

fn prepara(nome: &str, cache: &str) -> Ambiente {
    let tmp = std::env::temp_dir().join(format!("elfo-cache-{nome}-{}", std::process::id()));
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
    Ambiente { tmp, img }
}

impl Ambiente {
    fn roda(&self, args: &[&str]) -> Output {
        Command::new(LOADER)
            .arg("run")
            .arg(&self.img)
            .arg("-f")
            .arg(self.tmp.join("run.yml"))
            .args(args)
            .output()
            .unwrap()
    }

    fn dados(&self) -> PathBuf {
        self.tmp.join("dados")
    }
}

fn esperado(n: usize) -> Vec<u8> {
    (0..n)
        .flat_map(|i| std::iter::repeat_n(b'a' + (i % 26) as u8, 1000))
        .collect()
}

fn le(p: &Path) -> Vec<u8> {
    fs::read(p).unwrap()
}

#[test]
fn grava_em_lote_e_deixa_o_log_vazio() {
    let a = prepara("lote", "8MB");
    let o = a.roda(&["grava", "/dados/x.bin", "300"]);
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    assert_eq!(le(&a.dados().join("x.bin")), esperado(300));
    assert!(a.dados().join(".elfo/cache.bin").exists());
    // Uma partida depois de um encerramento normal não tem o que recuperar.
    let o = a.roda(&["grava", "/dados/y.bin", "1"]);
    assert!(
        !String::from_utf8_lossy(&o.stderr).contains("recuperados"),
        "{}",
        describe(&o)
    );
    let _ = fs::remove_dir_all(&a.tmp);
}

#[test]
fn coerencia_com_leitura_stat_rename_truncate_e_fsync() {
    let a = prepara("coer", "8MB");
    let o = a.roda(&["coerencia", "/dados"]);
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("coerente"),
        "{}",
        describe(&o)
    );
    assert_eq!(le(&a.dados().join("m49.txt")).len(), 100);
    let _ = fs::remove_dir_all(&a.tmp);
}

#[test]
fn recupera_o_que_a_execucao_morta_nao_gravou() {
    let a = prepara("morte", "8MB");
    // O arquivo já existe no disco: um novo, ainda só na RAM, se perderia com a morte.
    fs::write(a.dados().join("z.bin"), "").unwrap();
    let o = a.roda(&["grava", "/dados/z.bin", "200", "mata"]);
    assert_ne!(o.status.code(), Some(0), "{}", describe(&o));
    // Morreu antes de drenar: o destino está incompleto.
    let antes = fs::metadata(a.dados().join("z.bin")).map_or(0, |m| m.len());
    assert!(antes < 200_000, "tamanho antes: {antes}");
    // A execução seguinte reaplica o log ao montar o volume.
    let o = a.roda(&["lista", "/dados"]);
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("registros recuperados"),
        "{}",
        describe(&o)
    );
    assert_eq!(le(&a.dados().join("z.bin")), esperado(200));
    let _ = fs::remove_dir_all(&a.tmp);
}

#[test]
fn log_nao_aparece_na_listagem_e_ram_nao_recupera() {
    let a = prepara("lista", "8MB");
    fs::write(a.dados().join("visivel.txt"), "x").unwrap();
    let o = a.roda(&["lista", "/dados"]);
    let s = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        s.contains("visivel.txt") && !s.contains(".elfo"),
        "{}",
        describe(&o)
    );
    let _ = fs::remove_dir_all(&a.tmp);

    let r = prepara("ram", "{size: 8MB, storage: ram}");
    let o = r.roda(&["grava", "/dados/r.bin", "10", "mata"]);
    assert_ne!(o.status.code(), Some(0), "{}", describe(&o));
    let o = r.roda(&["lista", "/dados"]);
    assert!(
        !String::from_utf8_lossy(&o.stderr).contains("recuperados"),
        "{}",
        describe(&o)
    );
    assert!(!r.dados().join(".elfo").exists());
    let _ = fs::remove_dir_all(&r.tmp);
}

#[test]
fn segundo_loader_no_mesmo_cache_falha_com_erro_claro() {
    let a = prepara("excl", "8MB");
    // Segura o log aberto sem compartilhamento, como um loader vivo faria.
    fs::create_dir_all(a.dados().join(".elfo")).unwrap();
    let preso = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(a.dados().join(".elfo/cache.bin"))
            .unwrap()
    };
    let o = a.roda(&["lista", "/dados"]);
    assert_ne!(o.status.code(), Some(0), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("outro loader"),
        "{}",
        describe(&o)
    );
    drop(preso);
    let _ = fs::remove_dir_all(&a.tmp);
}
