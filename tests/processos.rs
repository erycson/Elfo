//! fork, exec, pipes, wait, sinais básicos, poll, select e epoll.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

/// Raiz própria: o teste cria arquivos na raiz do convidado.
fn raiz_com(origem: PathBuf, nome: &str, destino: &str) -> (PathBuf, PathBuf) {
    let raiz = std::env::temp_dir().join(format!("elfo-{nome}-{}", std::process::id()));
    let programa = raiz.join(destino);
    std::fs::create_dir_all(programa.parent().expect("pasta do programa")).expect("criar a raiz");
    std::fs::create_dir_all(raiz.join("tmp")).expect("criar /tmp");
    std::fs::copy(origem, &programa).expect("copiar o programa");
    (raiz, programa)
}

fn processos(nome: &str, extra: &[(&str, &str)]) {
    let (raiz, programa) = raiz_com(fixture("musl/processos"), nome, "processos");
    let mut env = vec![("ELFO_ROOT", raiz.to_str().expect("caminho em UTF-8"))];
    env.extend_from_slice(extra);
    let out = run_loader(&programa, &[], &env);
    std::fs::remove_dir_all(&raiz).expect("limpar a raiz");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "processos: tudo certo\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn com_trampolins() {
    processos("proc-tramp", &[]);
}

#[test]
fn sem_trampolins() {
    processos("proc-veh", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn com_tmpfs_em_ram() {
    processos("proc-ram", &[("ELFO_TMPFS", "/ram")]);
}

#[test]
fn esperas() {
    for (nome, extra) in [
        ("espera-tramp", None),
        ("espera-veh", Some(("ELFO_NO_TRAMP", "1"))),
    ] {
        let (raiz, programa) = raiz_com(fixture("musl/esperas"), nome, "esperas");
        let mut env = vec![("ELFO_ROOT", raiz.to_str().expect("caminho em UTF-8"))];
        env.extend(extra);
        let out = run_loader(&programa, &[], &env);
        std::fs::remove_dir_all(&raiz).expect("limpar a raiz");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "esperas: tudo certo\n",
            "{}",
            describe(&out)
        );
    }
}

#[test]
fn shell_do_busybox() {
    let origem = fixture("alpine/busybox");
    if !origem.exists() {
        eprintln!("sem fixtures/alpine/busybox: teste pulado");
        return;
    }
    let (raiz, programa) = raiz_com(origem, "proc-ash", "bin/busybox");
    let env = [("ELFO_ROOT", raiz.to_str().expect("caminho em UTF-8"))];
    let instala = run_loader(&programa, &["--install", "-s", "/bin"], &env);
    assert_eq!(instala.status.code(), Some(0), "{}", describe(&instala));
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
    let out = run_loader(&programa, &["sh", "-c", script], &env);
    std::fs::remove_dir_all(&raiz).expect("limpar a raiz");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "a\n30\n29\ny\ny\ndentro\nF\nst=0\n5\npegou\nfim\nv=um\nv=dois\nsem-entrada\n",
        "{}",
        describe(&out)
    );
}
