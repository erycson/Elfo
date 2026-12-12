//! fork, exec, pipes, wait, sinais básicos, poll, select e epoll.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

/// Raiz própria: o teste cria arquivos na raiz do convidado.
fn root_with(origin: PathBuf, name: &str, destination: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("elfo-{name}-{}", std::process::id()));
    let program = root.join(destination);
    std::fs::create_dir_all(program.parent().expect("pasta do programa")).expect("criar a raiz");
    std::fs::create_dir_all(root.join("tmp")).expect("criar /tmp");
    std::fs::copy(origin, &program).expect("copiar o programa");
    (root, program)
}

fn processes(name: &str, extra: &[(&str, &str)]) {
    let (root, program) = root_with(fixture("musl/processes"), name, "processos");
    let mut env = vec![("ELFO_ROOT", root.to_str().expect("caminho em UTF-8"))];
    env.extend_from_slice(extra);
    let out = run_loader(&program, &[], &env);
    std::fs::remove_dir_all(&root).expect("limpar a raiz");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "processos: tudo certo\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn with_trampolines() {
    processes("proc-tramp", &[]);
}

#[test]
fn without_trampolines() {
    processes("proc-veh", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn with_tmpfs_in_ram() {
    processes("proc-ram", &[("ELFO_TMPFS", "/ram")]);
}

#[test]
fn waits() {
    for (name, extra) in [
        ("espera-tramp", None),
        ("espera-veh", Some(("ELFO_NO_TRAMP", "1"))),
    ] {
        let (root, program) = root_with(fixture("musl/waits"), name, "esperas");
        let mut env = vec![("ELFO_ROOT", root.to_str().expect("caminho em UTF-8"))];
        env.extend(extra);
        let out = run_loader(&program, &[], &env);
        std::fs::remove_dir_all(&root).expect("limpar a raiz");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "esperas: tudo certo\n",
            "{}",
            describe(&out)
        );
    }
}

#[test]
fn busybox_shell() {
    let origin = fixture("alpine/busybox");
    if !origin.exists() {
        eprintln!("sem fixtures/alpine/busybox: teste pulado");
        return;
    }
    let (root, program) = root_with(origin, "proc-ash", "bin/busybox");
    let env = [("ELFO_ROOT", root.to_str().expect("caminho em UTF-8"))];
    let install = run_loader(&program, &["--install", "-s", "/bin"], &env);
    assert_eq!(install.status.code(), Some(0), "{}", describe(&install));
    let script = r#"export PATH=/bin
echo a | cat
seq 1 30 | sort -rn | head -n 2
yes | head -n 2
x=$(echo dentro); echo $x
(cd /tmp; echo f > f; cat f | tr a-z A-Z)
sleep 0 & wait $!; echo st=$?
sh -c "exit 5"; echo $?
trap "echo pegou" INT; kill -INT $$; echo fim
printf "um\ndois\n" | while read v; do echo v=$v; done
read -t 1 v < /dev/null || echo sem-entrada"#;
    let out = run_loader(&program, &["sh", "-c", script], &env);
    std::fs::remove_dir_all(&root).expect("limpar a raiz");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "a\n30\n29\ny\ny\ndentro\nF\nst=0\n5\npegou\nfim\nv=um\nv=dois\nsem-entrada\n",
        "{}",
        describe(&out)
    );
}
