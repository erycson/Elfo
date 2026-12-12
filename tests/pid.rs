//! PID do contêiner: o primeiro processo é o 1 (pai 0), os filhos seguem 2, 3… e `kill`, `wait`,
//! `/proc` e `$PPID` usam esses números, nunca os do Windows.

#[allow(dead_code)]
mod common;
use common::{describe, fixture};
use std::fs;
use std::process::Command;

const LOADER: &str = env!("CARGO_BIN_EXE_loader");

#[test]
fn pids_do_conteiner_comecam_em_1() {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("pulando: rode fixtures/alpine/fetch.ps1");
        return;
    }
    let tmp = std::env::temp_dir().join(format!("elfo-pid-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    fs::write(
        tmp.join("build.yml"),
        "services:\n  app:\n    entrypoint: /bin/busybox\n",
    )
    .unwrap();
    fs::write(
        tmp.join("run.yml"),
        "services:\n  app:\n    image: app.tar\n",
    )
    .unwrap();
    let b = Command::new(LOADER)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let roteiro = r#"B=/bin/busybox
echo eu=$$ pai=$PPID
$B sh -c 'echo filho=$$ pai=$PPID'
$B cat /proc/self/stat | $B cut -d' ' -f1,4,5,6
$B sleep 30 &
alvo=$!
kill $alvo
wait $alvo
echo morto=$?
kill -0 4000000 2>/dev/null
echo inexistente=$?
"#;
    let r = Command::new(LOADER)
        .args(["run", "-f"])
        .arg(tmp.join("run.yml"))
        .args(["sh", "-c", roteiro])
        .output()
        .unwrap();
    let saida = String::from_utf8_lossy(&r.stdout);
    let linhas: Vec<&str> = saida.lines().collect();
    assert_eq!(linhas[0], "eu=1 pai=0", "{}", describe(&r));
    assert_eq!(linhas[1], "filho=2 pai=1", "{}", describe(&r));
    // pid, ppid, pgrp, sid do `cat` (terceiro processo).
    assert_eq!(linhas[2], "3 1 1 1", "{}", describe(&r));
    assert_eq!(linhas[3], "morto=143", "{}", describe(&r));
    assert_eq!(linhas[4], "inexistente=1", "{}", describe(&r));
    let _ = fs::remove_dir_all(&tmp);
}
