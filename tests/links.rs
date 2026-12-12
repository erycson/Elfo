//! Links simbólicos no disco: nativos do Windows quando é seguro, formato LX no resto, e o
//! `readlink` sempre devolve o texto do Linux.

mod common;
use common::{describe, fixture, run_loader};

/// A etiqueta do reparse point: `0xa000000c` é o link simbólico do Windows, `0xa000001d` o do WSL.
fn native(p: &std::path::Path) -> bool {
    let o = std::process::Command::new("fsutil")
        .args(["reparsepoint", "query"])
        .arg(p)
        .output()
        .unwrap();
    let t = String::from_utf8_lossy(&o.stdout).to_lowercase();
    assert!(t.contains("0xa000000c") || t.contains("0xa000001d"), "{t}");
    t.contains("0xa000000c")
}

#[test]
fn native_and_lx_links_on_disk() {
    let root = std::env::temp_dir().join(format!("elfo-links-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let r = root.to_str().unwrap();
    let out = run_loader(&fixture("musl/links"), &[], &[("ELFO_ROOT", r)]);
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    let output = String::from_utf8_lossy(&out.stdout).into_owned();
    for expected in [
        "s1=0\ns2=0\ns3=0\ns4=0\ns5=0\ns6=0\ns7=0\ns8=0\ns9=0\n",
        "l1=alvo.txt lnk=1 tam=8\n",
        "ld=sub lnk=1 tam=3\n",
        "sub/up=../alvo.txt lnk=1 tam=11\n",
        "l2=nao-existe lnk=1 tam=10\n",
        "l3=/etc/passwd lnk=1 tam=11\n",
        "esc=.. lnk=1 tam=2\n",
        "lc=a:b lnk=1 tam=3\n",
        "lp=./alvo.txt lnk=1 tam=10\n",
        "ldup=sub//dentro.txt lnk=1 tam=15\n",
        "le l1=conteudo\n",
        "le ld/dentro.txt=dir\n",
        "le sub/up=conteudo\n",
        "le lc=dois-pontos\n",
        "le lp=conteudo\n",
        "le ldup=dir\n",
        "dup=-1 errno=17\n",
        "u1=0 u2=0\n",
        "l1=erro 2\n",
        "rename=0\n",
        "lp2=./alvo.txt lnk=1 tam=10\n",
        "le lp2=conteudo\n",
        "le alvo.txt=conteudo\n",
    ] {
        assert!(output.contains(expected), "falta {expected:?}\n{output}");
    }
    // `unlink` do link não leva o alvo; os nativos são links do Windows, os outros não.
    assert!(root.join("alvo.txt").exists() && root.join("sub").is_dir());
    assert!(
        native(&root.join("sub/up"))
            && native(&root.join("lc"))
            && native(&root.join("lp2"))
            && native(&root.join("ldup"))
    );
    for lx in ["l2", "l3", "esc"] {
        assert!(!native(&root.join(lx)), "{lx} deveria ser LX");
    }
    assert_eq!(
        std::fs::read_to_string(root.join("lp2")).unwrap(),
        "conteudo"
    );
    let _ = std::fs::remove_dir_all(&root);
}
