//! Overlay naming layer: a new file on a cached volume only reaches the disk when
//! needed. The tests look at the host folder from outside while the guest runs.

#[allow(dead_code)]
mod common;
use common::{InTime, describe, fixture};
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const LOADER: &str = env!("CARGO_BIN_EXE_elfo");

struct Environment {
    tmp: PathBuf,
    img: PathBuf,
}

fn prepare(name: &str, cache: &str) -> Environment {
    let tmp = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-overlay-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(rootfs.join("bin")).unwrap();
    fs::copy(fixture("musl/overlay"), rootfs.join("bin/app")).unwrap();
    fs::create_dir_all(tmp.join("data")).unwrap();
    let build = tmp.join("build.yml");
    fs::write(&build, "services:\n  app:\n    entrypoint: /bin/app\n").unwrap();
    let img = tmp.join("app.tar");
    let b = Command::new(LOADER)
        .arg("build")
        .arg(&rootfs)
        .arg(&build)
        .arg("-o")
        .arg(&img)
        .output_in_time()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    fs::write(
        tmp.join("run.yml"),
        format!(
            "services:\n  app:\n    image: app.tar\n    volumes:\n      - source: '{}'\n        \
             target: /data\n        type: bind\n        cache: {cache}\n",
            tmp.join("data").display()
        ),
    )
    .unwrap();
    Environment { tmp, img }
}

impl Environment {
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(LOADER);
        c.arg("run")
            .arg(&self.img)
            .arg("-f")
            .arg(self.tmp.join("run.yml"))
            .args(args);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output_in_time().unwrap()
    }

    fn start(&self, args: &[&str]) -> Child {
        self.command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_in_time()
            .unwrap()
    }

    fn data(&self) -> PathBuf {
        self.tmp.join("data")
    }

    /// Names in the data folder, excluding the cache log one.
    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.data())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != ".elfo")
            .collect();
        v.sort();
        v
    }
}

impl Drop for Environment {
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

/// Only a safety net against a hang: no test passes or fails by how fast the machine is.
const DEADLINE: Duration = Duration::from_secs(60);

/// Waits until the guest says it is at its gate, where it stays until `release`.
fn reach(c: &mut Child) {
    let mut out = c.stdout.take().expect("piped");
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // Byte by byte: what follows the line is left for `wait_with_output`.
        let (mut line, mut b) = (Vec::new(), [0u8]);
        while !line.ends_with(b"\n") && out.read(&mut b).is_ok_and(|n| n == 1) {
            line.push(b[0]);
        }
        let _ = send.send((line, out));
    });
    let Ok((line, out)) = receive.recv_timeout(DEADLINE) else {
        let _ = c.kill();
        panic!("the guest never reached its gate");
    };
    c.stdout = Some(out);
    assert_eq!(String::from_utf8_lossy(&line), "at\n");
}

/// Lets the guest at its gate go on to the end.
fn release(mut c: Child) {
    c.stdin.take().expect("piped").write_all(b"\n").unwrap();
    ok(&c.wait_with_output().unwrap());
}

/// Waits for `cond` with the process still running; returns whether the condition held before exit.
fn wait(c: &mut Child, until: Duration, cond: impl Fn() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < until {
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
fn deleted_temporary_never_reaches_disk() {
    let a = prepare("temp", "8MB");
    // A file older than the cache's age goes to disk, rightly: only a run that deleted it sooner,
    // by the guest's own clock, says anything. A loaded machine takes another try.
    let begin = Instant::now();
    loop {
        let mut c = a.start(&["temp", "/data"]);
        let file = a.data().join("a.tmp");
        let mut seen = false;
        // Held open, then closed: the host folder has gained nothing.
        for _ in 0..2 {
            reach(&mut c);
            seen |= file.exists();
            c.stdin.as_mut().expect("piped").write_all(b"\n").unwrap();
        }
        let o = c.wait_with_output().unwrap();
        ok(&o);
        assert!(a.names().is_empty(), "{:?}", a.names());
        let out = String::from_utf8_lossy(&o.stdout);
        let age: u64 = out
            .split_whitespace()
            .last()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("{}", describe(&o)));
        if age < 1000 {
            assert!(!seen, "the temporary file showed up on disk");
            break;
        }
        assert!(begin.elapsed() < DEADLINE, "never deleted within a second");
    }
}

#[test]
fn surviving_file_reaches_disk_on_exit_with_mode() {
    let a = prepare("stays", "8MB");
    ok(&a.run(&["stays", "/data"]));
    assert_eq!(fs::read(a.data().join("a.tmp")).unwrap(), b"hi!");
    // Mode 0640 survives: another run checks it.
    ok(&a.run(&["check", "/data"]));
}

#[test]
fn mode_and_size_hold_before_and_after_flush() {
    let a = prepare("stat", "8MB");
    ok(&a.run(&["stat", "/data"]));
}

#[test]
fn age_carries_file_to_disk_with_live_process() {
    let a = prepare("age", "8MB");
    let mut c = a.start(&["age", "/data"]);
    let p = a.data().join("a.tmp");
    reach(&mut c);
    // The guest does nothing more: only the age of the file can take it to the disk.
    assert!(
        wait(&mut c, DEADLINE, || fs::read(&p).is_ok_and(|d| d == b"abc")),
        "the file did not reach the disk while the process was alive"
    );
    release(c);
    assert_eq!(fs::read(&p).unwrap(), b"abc");
}

#[test]
fn fsync_writes_immediately() {
    let a = prepare("fsync", "8MB");
    let mut c = a.start(&["fsync", "/data"]);
    let p = a.data().join("a.tmp");
    reach(&mut c);
    // Looked at once, as soon as `fsync` has returned: the content is already there.
    assert!(
        fs::read(&p).is_ok_and(|d| d == b"dur"),
        "fsync did not take the file to disk"
    );
    release(c);
}

#[test]
fn descriptors_stay_correct_after_flush() {
    let a = prepare("pos", "8MB");
    ok(&a.run(&["pos", "/data"]));
    assert_eq!(fs::read(a.data().join("a.tmp")).unwrap(), b"abcdef");
}

#[test]
fn batch_write_does_not_move_the_descriptor_position() {
    let a = prepare("position", "8MB");
    fs::write(a.data().join("a.tmp"), "hello").unwrap();
    ok(&a.run(&["position", "/data"]));
    assert_eq!(fs::read(a.data().join("a.tmp")).unwrap(), b"XYZlo!");
}

#[test]
fn path_operations_flush_first_and_stay_correct() {
    let a = prepare("path", "8MB");
    ok(&a.run(&["path", "/data"]));
    assert_eq!(fs::read(a.data().join("b.txt")).unwrap(), b"12ab");
    assert_eq!(a.names(), ["b.txt"]);
}

#[test]
fn descriptor_sent_by_scm_rights_carries_file_to_disk() {
    let a = prepare("scm", "8MB");
    ok(&a.run(&["scm", "/data"]));
    assert_eq!(fs::read(a.data().join("a.tmp")).unwrap(), b"hXY");
}

#[test]
fn rename_in_layer_and_over_disk_file() {
    let a = prepare("rename", "8MB");
    fs::write(a.data().join("existing.txt"), "old").unwrap();
    ok(&a.run(&["rename", "/data"]));
    assert_eq!(fs::read(a.data().join("b.txt")).unwrap(), b"stuff");
    assert_eq!(fs::read(a.data().join("existing.txt")).unwrap(), b"new!");
    assert_eq!(a.names(), ["b.txt", "existing.txt"]);
}

#[test]
fn excl_trunc_append_and_unlink_with_open_descriptor() {
    let a = prepare("excl", "8MB");
    ok(&a.run(&["excl", "/data"]));
    assert!(a.names().is_empty(), "{:?}", a.names());
}

#[test]
fn dir_with_new_file_lists_and_is_not_removed() {
    let a = prepare("dir", "8MB");
    ok(&a.run(&["dir", "/data"]));
    assert!(a.names().is_empty(), "{:?}", a.names());
    let b = prepare("list", "8MB");
    ok(&b.run(&["list", "/data"]));
    assert_eq!(fs::read(b.data().join("a.tmp")).unwrap(), b"l");
}

#[test]
fn mmap_writes_the_whole_file() {
    let a = prepare("mmap", "8MB");
    ok(&a.run(&["mmap", "/data"]));
    let d = fs::read(a.data().join("a.tmp")).unwrap();
    assert_eq!(d.len(), 4096);
    assert!(d.starts_with(b"mapped\0"));
}

#[test]
fn fork_carries_file_to_disk_and_child_sees_it() {
    let a = prepare("fork", "8MB");
    ok(&a.run(&["fork", "/data"]));
    assert_eq!(fs::read(a.data().join("a.tmp")).unwrap(), b"dad-child");
}

#[test]
fn volume_without_cache_stays_direct() {
    let a = prepare("direct", "direct");
    let mut c = a.start(&["held", "/data"]);
    let p = a.data().join("a.tmp");
    reach(&mut c);
    // Looked at once, as soon as the guest has written: it did nothing else that could flush.
    assert!(
        fs::read(&p).is_ok_and(|d| d == [b'x'; 5000]),
        "without cache the file must be on disk as soon as it is written"
    );
    release(c);
}

#[test]
fn many_temporaries() {
    let a = prepare("many", "8MB");
    let o = a.run(&["many", "/data", "500"]);
    ok(&o);
    assert!(a.names().is_empty(), "{:?}", a.names());
}
