//! O_TMPFILE, RENAME_EXCHANGE and renames of directories on disk, as ext4 has them.

mod common;

use common::{InTime, describe, fixture};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// What `renames` prints on Linux.
const UNNAMED: &str = "\
tmpfile 0 nlink 0 mode 644 size 5 in-folder 0 here 2 rdonly 22 excl 2 2 file 20 missing 2
named taken 17 child 0 nlink 1 same 1 text hello again 0 nlink 2 after hello more mode 600 here 2 third 0 hello";
const TRADED: &str = "\
exchange 0 b a ino 1 mode 600 ino 1 nlink 1 open A name 0 A link 0 a b back 0
folders 0 1 2 by-fd 0 text 1 file 0 b 1 back 0 here 6 same 0 missing 2 inside 22 22";
const FOLDERS: &str = "\
over full 39 noreplace 17 file 20 empty 0
in use 0 f g child 0 open F nlink 1 by-fd 0 gone 2 over empty 0 F mapped 0 M removed 0 here 8
heard last 300 others 0
";

/// With a second mount, what crosses to it: EXDEV, but for a link to a name that is taken.
fn expected(two: bool) -> String {
    let [link, trade] = if two {
        [" far 18", " far 18 18 17 18"]
    } else {
        [""; 2]
    };
    format!("{UNNAMED}{link}\n{TRADED}{trade}\n{FOLDERS}")
}

fn at(name: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-renames-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&root).expect("create the folder");
    root
}

#[test]
fn a_folder_of_windows() {
    let root = at("alone");
    std::fs::create_dir(root.join("w")).expect("create the folder");
    let out = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/renames"))
        .arg("/w")
        .env("ELFO_ROOT", &root)
        .env("ELFO_SANDBOX", "0")
        .output_in_time()
        .expect("run the loader");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(text, expected(false), "{}", describe(&out));
    // None of the names used on the way is left.
    let left = std::fs::read_dir(root.join("w")).expect("list").count();
    let above = std::fs::read_dir(&root).expect("list").count();
    assert_eq!((left, above), (1, 1));
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn volumes_of_a_container() {
    let root = at("volumes");
    let (home, ctx, bind) = (root.join("home"), root.join("ctx"), root.join("bind"));
    for dir in [&ctx, &bind] {
        std::fs::create_dir_all(dir).expect("create the folder");
    }
    std::fs::copy(fixture("musl/renames"), ctx.join("renames")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY renames /renames\nENTRYPOINT [\"/renames\"]\n",
    )
    .expect("write");
    let elfo = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", &home)
            .stdin(Stdio::null())
            .output_in_time()
            .expect("run the loader")
    };
    let built = elfo(&["build", "-t", "rn:1", ctx.to_str().expect("utf8")]);
    assert!(built.status.success(), "{}", describe(&built));
    let bound = format!("{}:/bind", bind.display());
    let run = |on: &str, other: &str| {
        let out = elfo(&[
            "run",
            "--rm",
            "-v",
            "names:/data",
            "-v",
            &bound,
            "rn:1",
            on,
            other,
        ]);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(text, expected(true), "on {on}: {}", describe(&out));
    };
    run("/bind", "/data");
    let names = std::fs::read_dir(&bind).expect("list");
    let names: Vec<_> = names.map(|e| e.expect("an entry").file_name()).collect();
    assert_eq!(names, ["work"]);
    std::fs::remove_dir_all(bind.join("work")).expect("remove");
    run("/data", "/bind");
    std::fs::remove_dir_all(&root).ok();
}
