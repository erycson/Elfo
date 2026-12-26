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

/// The process that exchanges two names ends between two of the steps: the next look at the folder
/// finds them as they were, or traded, and no other name.
#[test]
fn an_exchange_cut_short_is_finished_or_undone() {
    let root = at("cut");
    let run = |what: &str, end: &str| {
        Command::new(env!("CARGO_BIN_EXE_elfo"))
            .arg(fixture("musl/exchange_end"))
            .args([what, "/w"])
            .env("ELFO_ROOT", &root)
            .env("ELFO_SANDBOX", "0")
            .env("ELFO_END_IN_EXCHANGE", end)
            .output_in_time()
            .expect("run the loader")
    };
    let seen = |a: &str, b: &str, f: &str, g: &str| {
        format!("a/x {a}\nb/x {b}\nf {f}\ng {g}\n.: a b f g\na: x\nb: x\n")
    };
    // Which exchange, where it ends, and whether it had got far enough to be finished.
    let cases = [
        ("folders", "parked", false),
        ("folders", "first", false),
        ("folders", "second", true),
        ("files", "first", true),
    ];
    for (what, end, finished) in cases {
        // Two files both keep their names all along, so only reading the folder shows it; a
        // folder is also missed by its name.
        let looks: &[&str] = match what {
            "files" => &["list"],
            _ => &["look", "list"],
        };
        for &look in looks {
            let w = root.join("w");
            let _ = std::fs::remove_dir_all(&w);
            for (name, text) in [("a/x", "A"), ("b/x", "B"), ("f", "F"), ("g", "G")] {
                let path = w.join(name);
                std::fs::create_dir_all(path.parent().expect("a folder")).expect("make");
                std::fs::write(path, text).expect("write");
            }
            let out = run(what, end);
            assert_eq!(
                out.status.code(),
                Some(99),
                "{what} {end}: {}",
                describe(&out)
            );
            let out = run(look, "");
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            if look == "list" {
                let first = text.find('\n').map_or(0, |i| i + 1);
                assert_eq!(&text[..first], ".: a b f g\n", "{what} {end}");
                text.drain(..first);
            }
            let (ab, fg) = match (what, finished) {
                ("folders", true) => (("B", "A"), ("F", "G")),
                ("folders", false) => (("A", "B"), ("F", "G")),
                (_, _) => (("A", "B"), ("G", "F")),
            };
            let expected = seen(ab.0, ab.1, fg.0, fg.1);
            assert_eq!(text, expected, "{what} {end} {look}: {}", describe(&out));
            // Nothing of the exchange is left on the disk, neither here nor above.
            let left: Vec<String> = [&w, &root]
                .iter()
                .flat_map(|d| std::fs::read_dir(d).expect("list"))
                .map(|e| {
                    e.expect("an entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .filter(|n| n.starts_with(".elfo~"))
                .collect();
            assert_eq!(left, Vec::<String>::new(), "{what} {end} {look}");
        }
    }
    // Whole ones still work.
    for what in ["folders", "files"] {
        let out = run(what, "");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "exchange 0\n");
    }
    std::fs::remove_dir_all(&root).ok();
}

/// A file a program of Windows holds open. One that lets others delete it (`FILE_SHARE_DELETE`)
/// is as on Linux. NTFS refuses to take the name of one that does not, so `EBUSY` says so.
#[test]
fn a_file_held_by_a_program_of_windows() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = at("held");
    let run = |share: u32| {
        let w = root.join("w");
        let _ = std::fs::remove_dir_all(&w);
        std::fs::create_dir_all(w.join("d")).expect("make");
        std::fs::write(w.join("d/f"), "old").expect("write");
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(share)
            .open(w.join("d/f"))
            .expect("hold");
        let out = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .arg(fixture("musl/held"))
            .arg("/w")
            .env("ELFO_ROOT", &root)
            .env("ELFO_SANDBOX", "0")
            .output_in_time()
            .expect("run the loader");
        drop(held);
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let linux = "over 0 new -\nrename 0 -\nfolder 0 -\nunlink 2 there 0\nagain -\n";
    // Read, write and delete.
    assert_eq!(run(1 | 2 | 4), linux);
    // 16 is EBUSY.
    let refused = "over 16 old new\nrename 16 old\nfolder 16 old\nunlink 16 there 1\nagain two\n";
    assert_eq!(run(1 | 2), refused);
    std::fs::remove_dir_all(&root).ok();
}
