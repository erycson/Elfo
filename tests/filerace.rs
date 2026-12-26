//! Many processes and threads after the same names at once, in one container and in two that share
//! a volume: each name is made, linked, taken or removed once, and no write is lost.

mod common;

use common::{InTime, describe, fixture};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const PROCESSES: usize = 3;
const THREADS: usize = 4;
const ROUNDS: usize = 120;

struct Rig {
    root: PathBuf,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("elfo-filerace-{}-{name}", std::process::id()));
        let ctx = root.join("ctx");
        std::fs::create_dir_all(&ctx).expect("create the folder");
        std::fs::create_dir_all(root.join("bind")).expect("create the folder");
        std::fs::copy(fixture("musl/filerace"), ctx.join("filerace")).expect("copy");
        for name in ["one", "two"] {
            std::fs::write(ctx.join(name), [b'i'; 100_000]).expect("write");
        }
        std::fs::write(
            ctx.join("Dockerfile"),
            "FROM scratch\nCOPY filerace one two /\nENTRYPOINT [\"/filerace\"]\n",
        )
        .expect("write");
        let rig = Rig { root };
        let built = rig.elfo(&["build", "-t", "fr:1", ctx.to_str().expect("utf8")]);
        assert!(built.status.success(), "{}", describe(&built));
        rig
    }

    fn elfo(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", self.root.join("home"))
            .stdin(Stdio::null())
            .output_in_time()
            .expect("run the loader")
    }

    /// One run of the program, with `options` for its container; what it printed.
    fn run(&self, options: &[&str], args: &[&str]) -> String {
        let line = [&["run", "--rm"], options, &["fr:1"], args].concat();
        let out = self.elfo(&line);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.status.success(), "{}", describe(&out));
        assert!(text.ends_with("bad 0\n"), "{}", describe(&out));
        text
    }

    /// The race in `dir`, between the workers of two containers.
    fn race(&self, options: &[&str], dir: &str) {
        let [processes, threads, rounds] = [PROCESSES, THREADS, ROUNDS].map(|n| n.to_string());
        let how = [&processes, &threads, &rounds].map(String::as_str);
        self.run(options, &["make", dir, &rounds]);
        let texts = std::thread::scope(|s| {
            let run = |id| {
                s.spawn(move || self.run(options, &[&["run", dir, "2", id], &how[..]].concat()))
            };
            [run("0"), run("1")].map(|r| r.join().expect("a run"))
        });
        won_once(&texts);
        self.run(options, &[&["check", dir, "2"], &how[..]].concat());
    }

    /// The same between those of one container.
    fn race_alone(&self, options: &[&str], dir: &str) {
        let [processes, threads, rounds] = [PROCESSES, THREADS, ROUNDS].map(|n| n.to_string());
        won_once(&[self.run(
            options,
            &["all", dir, "1", "0", &processes, &threads, &rounds],
        )]);
    }
}

/// Of all that tried, one got each name.
fn won_once(texts: &[String]) {
    for kind in ["excl", "mkdir", "link", "rename", "unlink", "rmdir"] {
        let won = |text: &String| {
            let mut words = text.split_whitespace();
            words.find(|&w| w == kind)?;
            words.next()?.parse::<usize>().ok()
        };
        let all: usize = texts.iter().map(|t| won(t).expect("a count")).sum();
        assert_eq!(all, ROUNDS, "{kind}: {texts:?}");
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).ok();
    }
}

#[test]
fn in_memory() {
    let rig = Rig::new("memory");
    rig.race_alone(&[], "/r");
    // A volume in memory lasts as long as a container has it.
    let options = ["--opt", "type=tmpfs", "--opt", "device=tmpfs"];
    let made = rig.elfo(&[&["volume", "create"], &options[..], &["mem"]].concat());
    assert!(made.status.success(), "{}", describe(&made));
    let held = rig.elfo(&[
        "run", "-d", "--name", "holder", "-v", "mem:/m", "fr:1", "hold",
    ]);
    assert!(held.status.success(), "{}", describe(&held));
    rig.race(&["-v", "mem:/m"], "/m/r");
    let gone = rig.elfo(&["rm", "-f", "holder"]);
    assert!(gone.status.success(), "{}", describe(&gone));
}

#[test]
fn a_file_of_the_image_changes_after_it_was_mapped() {
    let rig = Rig::new("mapped");
    rig.run(&[], &["mapped", "/one", "/two"]);
}

#[test]
fn in_a_named_volume() {
    let rig = Rig::new("volume");
    rig.race_alone(&["-v", "names:/data"], "/data/one");
    rig.race(&["-v", "names:/data"], "/data/two");
}

#[test]
fn in_a_folder_of_windows() {
    let rig = Rig::new("bind");
    let bound = format!("{}:/bind", rig.root.join("bind").display());
    rig.race_alone(&["-v", &bound], "/bind/one");
    rig.race(&["-v", &bound], "/bind/two");
}

#[test]
fn a_folder_that_closes_lets_nobody_through() {
    let rig = Rig::new("gate");
    let bound = format!("{}:/bind", rig.root.join("bind").display());
    rig.run(&[], &["gate", "/gate"]);
    rig.run(&["-v", "names:/data"], &["gate", "/data/gate"]);
    rig.run(&["-v", &bound], &["gate", "/bind/gate"]);
}
