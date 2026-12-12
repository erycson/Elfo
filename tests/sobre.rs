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

struct Ambiente {
    tmp: PathBuf,
    img: PathBuf,
}

fn prepara(nome: &str, cache: &str) -> Ambiente {
    let tmp = std::env::temp_dir().join(format!("elfo-sobre-{nome}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(rootfs.join("bin")).unwrap();
    fs::copy(fixture("musl/sobre"), rootfs.join("bin/app")).unwrap();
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
    fn comando(&self, args: &[&str]) -> Command {
        let mut c = Command::new(LOADER);
        c.arg("run")
            .arg(&self.img)
            .arg("-f")
            .arg(self.tmp.join("run.yml"))
            .args(args);
        c
    }

    fn roda(&self, args: &[&str]) -> Output {
        self.comando(args).output().unwrap()
    }

    fn inicia(&self, args: &[&str]) -> Child {
        self.comando(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn dados(&self) -> PathBuf {
        self.tmp.join("dados")
    }

    /// Nomes na pasta de dados, sem a do log do cache.
    fn nomes(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.dados())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != ".elfo")
            .collect();
        v.sort();
        v
    }
}

impl Drop for Ambiente {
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
fn espera(c: &mut Child, ate: Duration, cond: impl Fn() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < ate {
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
fn temporario_apagado_nunca_chega_ao_disco() {
    let a = prepara("temp", "8MB");
    let mut c = a.inicia(&["temp", "/dados"]);
    let dir = a.dados();
    // Enquanto o convidado segura o arquivo (400 ms), a pasta do host não ganha nada.
    let t = Instant::now();
    let mut visto = false;
    while c.try_wait().unwrap().is_none() && t.elapsed() < Duration::from_secs(30) {
        if dir.join("a.tmp").exists() {
            visto = true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let o = c.wait_with_output().unwrap();
    ok(&o);
    assert!(!visto, "o temporario apareceu no disco");
    assert!(a.nomes().is_empty(), "{:?}", a.nomes());
}

#[test]
fn arquivo_que_fica_chega_ao_disco_na_saida_com_modo() {
    let a = prepara("fica", "8MB");
    ok(&a.roda(&["fica", "/dados"]));
    assert_eq!(fs::read(a.dados().join("a.tmp")).unwrap(), b"ola");
    // O modo 0640 sobrevive: outra execução o confere.
    ok(&a.roda(&["confere", "/dados"]));
}

#[test]
fn modo_e_tamanho_valem_antes_e_depois_de_gravar() {
    let a = prepara("stat", "8MB");
    ok(&a.roda(&["stat", "/dados"]));
}

#[test]
fn idade_leva_o_arquivo_ao_disco_com_o_processo_vivo() {
    let a = prepara("idade", "8MB");
    let mut c = a.inicia(&["idade", "/dados"]);
    let p = a.dados().join("a.tmp");
    // 1 s de idade mais o passo da thread do cache; o convidado dorme 2,2 s.
    assert!(
        espera(&mut c, Duration::from_millis(2100), || p.exists()),
        "o arquivo nao chegou ao disco com o processo vivo"
    );
    let o = c.wait_with_output().unwrap();
    ok(&o);
    assert_eq!(fs::read(&p).unwrap(), b"abc");
}

#[test]
fn fsync_grava_na_hora() {
    let a = prepara("fsync", "8MB");
    let mut c = a.inicia(&["fsync", "/dados"]);
    let p = a.dados().join("a.tmp");
    assert!(
        espera(&mut c, Duration::from_millis(900), || {
            fs::read(&p).is_ok_and(|d| d == b"dur")
        }),
        "fsync nao levou o arquivo ao disco"
    );
    ok(&c.wait_with_output().unwrap());
}

#[test]
fn descritores_continuam_certos_depois_de_gravar() {
    let a = prepara("pos", "8MB");
    ok(&a.roda(&["pos", "/dados"]));
    assert_eq!(fs::read(a.dados().join("a.tmp")).unwrap(), b"abcdef");
}

#[test]
fn gravacao_em_lote_nao_mexe_na_posicao_do_descritor() {
    let a = prepara("posicao", "8MB");
    fs::write(a.dados().join("a.tmp"), "hello").unwrap();
    ok(&a.roda(&["posicao", "/dados"]));
    assert_eq!(fs::read(a.dados().join("a.tmp")).unwrap(), b"XYZlo!");
}

#[test]
fn operacoes_por_caminho_gravam_antes_e_continuam_certas() {
    let a = prepara("caminho", "8MB");
    ok(&a.roda(&["caminho", "/dados"]));
    assert_eq!(fs::read(a.dados().join("b.txt")).unwrap(), b"12ab");
    assert_eq!(a.nomes(), ["b.txt"]);
}

#[test]
fn descritor_enviado_por_scm_rights_leva_o_arquivo_ao_disco() {
    let a = prepara("scm", "8MB");
    ok(&a.roda(&["scm", "/dados"]));
    assert_eq!(fs::read(a.dados().join("a.tmp")).unwrap(), b"oXY");
}

#[test]
fn rename_na_camada_e_sobre_arquivo_do_disco() {
    let a = prepara("rename", "8MB");
    fs::write(a.dados().join("existente.txt"), "velho").unwrap();
    ok(&a.roda(&["renomeia", "/dados"]));
    assert_eq!(fs::read(a.dados().join("b.txt")).unwrap(), b"dados");
    assert_eq!(fs::read(a.dados().join("existente.txt")).unwrap(), b"novo");
    assert_eq!(a.nomes(), ["b.txt", "existente.txt"]);
}

#[test]
fn excl_trunc_append_e_unlink_com_descritor_aberto() {
    let a = prepara("excl", "8MB");
    ok(&a.roda(&["excl", "/dados"]));
    assert!(a.nomes().is_empty(), "{:?}", a.nomes());
}

#[test]
fn pasta_com_arquivo_novo_lista_e_nao_remove() {
    let a = prepara("dir", "8MB");
    ok(&a.roda(&["dir", "/dados"]));
    assert!(a.nomes().is_empty(), "{:?}", a.nomes());
    let b = prepara("lista", "8MB");
    ok(&b.roda(&["lista", "/dados"]));
    assert_eq!(fs::read(b.dados().join("a.tmp")).unwrap(), b"l");
}

#[test]
fn mmap_grava_o_arquivo_inteiro() {
    let a = prepara("mmap", "8MB");
    ok(&a.roda(&["mmap", "/dados"]));
    let d = fs::read(a.dados().join("a.tmp")).unwrap();
    assert_eq!(d.len(), 4096);
    assert!(d.starts_with(b"mapeado\0"));
}

#[test]
fn fork_leva_o_arquivo_ao_disco_e_o_filho_enxerga() {
    let a = prepara("fork", "8MB");
    ok(&a.roda(&["fork", "/dados"]));
    assert_eq!(fs::read(a.dados().join("a.tmp")).unwrap(), b"pai-filho");
}

#[test]
fn volume_sem_cache_continua_direto() {
    let a = prepara("direto", "direct");
    let mut c = a.inicia(&["temp", "/dados"]);
    let p = a.dados().join("a.tmp");
    assert!(
        espera(&mut c, Duration::from_millis(350), || p.exists()),
        "sem cache o arquivo tem de existir no disco logo"
    );
    ok(&c.wait_with_output().unwrap());
}

#[test]
fn muitos_temporarios() {
    let a = prepara("muitos", "8MB");
    let o = a.roda(&["muitos", "/dados", "500"]);
    ok(&o);
    assert!(a.nomes().is_empty(), "{:?}", a.nomes());
}
