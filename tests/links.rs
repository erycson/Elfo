//! Symbolic links on disk: native Windows ones when safe, LX format for the rest, and
//! `readlink` always returns the Linux text.

mod common;
use common::{InTime, describe, fixture, run_loader};

/// The reparse point tag: `0xa000000c` is the Windows symbolic link, `0xa000001d` the WSL one.
fn native(p: &std::path::Path) -> bool {
    let o = std::process::Command::new("fsutil")
        .args(["reparsepoint", "query"])
        .arg(p)
        .output_in_time()
        .unwrap();
    let t = String::from_utf8_lossy(&o.stdout).to_lowercase();
    assert!(t.contains("0xa000000c") || t.contains("0xa000001d"), "{t}");
    t.contains("0xa000000c")
}

#[test]
fn native_and_lx_links_on_disk() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-links-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let r = root.to_str().unwrap();
    let out = run_loader(&fixture("musl/links"), &[], &[("ELFO_ROOT", r)]);
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    let output = String::from_utf8_lossy(&out.stdout).into_owned();
    for expected in [
        "s1=0\ns2=0\ns3=0\ns4=0\ns5=0\ns6=0\ns7=0\ns8=0\ns9=0\n",
        "l1=target.txt lnk=1 size=10\n",
        "ld=sub lnk=1 size=3\n",
        "sub/up=../target.txt lnk=1 size=13\n",
        "l2=not-exists lnk=1 size=10\n",
        "l3=/etc/passwd lnk=1 size=11\n",
        "esc=.. lnk=1 size=2\n",
        "lc=a:b lnk=1 size=3\n",
        "lp=./target.txt lnk=1 size=12\n",
        "ldup=sub//inside.txt lnk=1 size=15\n",
        "read l1=contents\n",
        "read ld/inside.txt=dir\n",
        "read sub/up=contents\n",
        "read lc=colon-chars\n",
        "read lp=contents\n",
        "read ldup=dir\n",
        "dup=-1 errno=17\n",
        "u1=0 u2=0\n",
        "l1=error 2\n",
        "rename=0\n",
        "lp2=./target.txt lnk=1 size=12\n",
        "read lp2=contents\n",
        "read target.txt=contents\n",
    ] {
        assert!(output.contains(expected), "missing {expected:?}\n{output}");
    }
    // `unlink` of the link does not take the target; the native ones are Windows links, the others are not.
    assert!(root.join("target.txt").exists() && root.join("sub").is_dir());
    // Without the privilege (or Developer Mode) Windows refuses native links and all of them are LX.
    let allowed = std::os::windows::fs::symlink_file("x", root.join("probe")).is_ok();
    for n in ["sub/up", "lc", "lp2", "ldup"] {
        assert_eq!(native(&root.join(n)), allowed, "{n}");
    }
    for lx in ["l2", "l3", "esc"] {
        assert!(!native(&root.join(lx)), "{lx} should be LX");
    }
    // Windows only follows the native ones.
    if allowed {
        assert_eq!(
            std::fs::read_to_string(root.join("lp2")).unwrap(),
            "contents"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
