//! The terminal of an interactive container (`-t`): one for all its processes, with real programs
//! and real keys, in a console with no window.

mod common;

use common::console::Terminal;
use common::{InTime, describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// Without its space, which the console may show by moving the cursor.
const PROMPT: &str = "READY>";

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader")
}

/// A store with the image `bb`: busybox and a name for each of its programs.
fn store(name: &str) -> Option<PathBuf> {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return None;
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-tty-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (home, ctx) = (base.join("home"), base.join("ctx"));
    std::fs::create_dir_all(&home).expect("create the folder");
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nRUN [\"/bin/busybox\",\"--install\",\"-s\",\"/bin\"]\n\
         ENV PATH=/bin\nENV \"PS1=READY> \"\nCMD [\"sh\"]\n",
    )
    .expect("write");
    let o = elfo(&home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    Some(home)
}

/// A shell in a new container, at its prompt.
fn shell(home: &Path) -> Terminal {
    let mut t = Terminal::open(&["run", "-it", "--name", "tty", "bb"], home);
    t.expect(PROMPT);
    t
}

/// A shell that `exec -it` opened in a container that has no terminal itself.
fn second_shell(home: &Path) -> Terminal {
    let o = elfo(home, &["run", "-d", "--name", "tty", "bb", "sleep", "600"]);
    assert!(o.status.success(), "{}", describe(&o));
    let mut t = Terminal::open(&["exec", "-it", "tty", "sh"], home);
    t.expect(PROMPT);
    t
}

/// Runs `line` once the shell has given the terminal its settings back: keys typed before that would
/// not be shown as those of the program are.
fn begin(t: &mut Terminal, line: &str) {
    t.press(&format!("echo go$((1+1)); {line}\r"));
    t.expect("go2");
}

/// Runs `check` in a shell of `run -it` and in one of `exec -it`.
fn in_both(name: &str, check: impl Fn(&mut Terminal)) {
    let Some(home) = store(name) else { return };
    let mut t = shell(&home);
    check(&mut t);
    t.press("exit 7\r");
    assert_eq!(t.ends(), 7, "{}", t.text());
    assert!(elfo(&home, &["rm", "-f", "tty"]).status.success());
    let mut t = second_shell(&home);
    check(&mut t);
    t.press("exit 7\r");
    assert_eq!(t.ends(), 7, "{}", t.text());
    assert!(elfo(&home, &["rm", "-f", "tty"]).status.success());
}

#[test]
fn a_child_reads_the_terminal() {
    in_both("child", |t| {
        begin(t, "cat");
        t.press("one line\r");
        t.expect("one line\r\none line");
        t.press("\x04");
        t.expect(PROMPT);
        begin(t, "(read a; echo got=$a)");
        t.press("inner\r");
        t.expect("got=inner");
        begin(t, "read b; echo again=$b");
        t.press("outer\r");
        t.expect("again=outer");
        // Its input is not the terminal: the keys come from /dev/tty.
        begin(t, "echo piped | sh -c 'read x < /dev/tty; echo tty=$x'");
        t.press("keys\r");
        t.expect("tty=keys");
        t.expect(PROMPT);
    });
}

#[test]
fn the_settings_are_of_the_terminal() {
    in_both("stty", |t| {
        t.press("stty -a\r");
        t.expect("speed 38400 baud; rows 24; columns 80;");
        t.expect(" icanon ");
        t.expect(PROMPT);
        t.press("stty raw; stty -a; stty -raw; stty -a\r");
        t.expect("-icrnl");
        t.expect("-icanon");
        t.expect(" icrnl");
        t.expect(" icanon");
        t.expect(PROMPT);
        t.press("stty -echo\r");
        t.expect(PROMPT);
        t.press("echo hid$((1+1))den\r");
        t.expect("hid2den");
        assert!(!t.text().contains("hid$"), "{}", t.text());
        t.press("stty echo\r");
        t.expect(PROMPT);
    });
}

#[test]
fn an_editor_opens_and_quits() {
    in_both("vi", |t| {
        t.press("vi /made\r");
        t.expect("~");
        t.press("iwritten");
        t.expect("written");
        // Escape alone: with keys right after it, it would begin a sequence.
        t.press("\x1b");
        std::thread::sleep(Duration::from_millis(500));
        t.press(":wq\r");
        t.expect(PROMPT);
        t.press("cat /made; echo end$((1+1))\r");
        t.expect("written");
        t.expect("end2");
        t.expect(PROMPT);
    });
}

#[test]
fn ctrl_c_ends_the_program_in_front() {
    in_both("int", |t| {
        t.press("sleep 100\r");
        std::thread::sleep(Duration::from_millis(1500));
        t.press("\x03");
        t.expect(PROMPT);
        t.press("echo status=$?\r");
        t.expect("status=130");
        t.expect(PROMPT);
        // One in the background is not in front.
        t.press("sleep 100 &\r");
        t.expect(PROMPT);
        t.press("\x03");
        t.expect(PROMPT);
        t.press("kill -0 $! && echo alive$((1+1)); kill $!\r");
        t.expect("alive2");
        t.expect(PROMPT);
        t.press("sleep 100\r");
        std::thread::sleep(Duration::from_millis(1500));
        t.press("\x1c");
        t.expect(PROMPT);
        t.press("echo status=$?\r");
        t.expect("status=131");
        t.expect(PROMPT);
    });
}

#[test]
fn ctrl_z_stops_and_fg_goes_on() {
    in_both("susp", |t| {
        begin(t, "cat");
        t.press("first\r");
        t.expect("first\r\nfirst");
        t.press("\x1a");
        t.expect("Stopped");
        t.expect(PROMPT);
        begin(t, "fg");
        t.press("second\r");
        t.expect("second\r\nsecond");
        t.press("\x04");
        t.expect(PROMPT);
        // In the background it may not read: it stops until it is in front.
        t.press("cat &\r");
        t.expect(PROMPT);
        std::thread::sleep(Duration::from_millis(1000));
        t.press("jobs\r");
        t.expect("Stopped (tty input)");
        begin(t, "fg");
        t.press("third\r");
        t.expect("third\r\nthird");
        t.press("\x03");
        t.expect(PROMPT);
    });
}

#[test]
fn a_new_size_is_seen_and_told() {
    in_both("size", |t| {
        t.press("stty size\r");
        t.expect("24 80");
        t.expect(PROMPT);
        t.press("trap 'echo winch' WINCH\r");
        t.expect(PROMPT);
        t.resize(40, 100);
        std::thread::sleep(Duration::from_millis(1000));
        t.press("\r");
        t.expect("winch");
        t.press("stty size\r");
        t.expect("40 100");
        t.expect(PROMPT);
        t.resize(24, 80);
        std::thread::sleep(Duration::from_millis(1000));
    });
}

#[test]
fn a_stopped_container_gets_its_terminal_back() {
    let Some(home) = store("again") else { return };
    let t = shell(&home);
    t.press("exit\r");
    t.ends();
    let mut t = Terminal::open(&["start", "-ai", "tty"], &home);
    t.expect(PROMPT);
    begin(&mut t, "cat");
    t.press("typed\r");
    t.expect("typed\r\ntyped");
    t.press("\x03");
    t.expect(PROMPT);
    t.resize(40, 100);
    std::thread::sleep(Duration::from_millis(1000));
    t.press("stty size\r");
    t.expect("40 100");
    t.expect(PROMPT);
    t.press("exit 7\r");
    assert_eq!(t.ends(), 7, "{}", t.text());
}

/// The window is closed: the first program is told by SIGHUP, as with any terminal, and has the time
/// to do something about it.
#[test]
fn a_closed_window_hangs_up() {
    let Some(home) = store("hup") else { return };
    let script = "trap 'echo over > /over; exit 9' HUP; echo ready; while :; do sleep 1; done";
    let args = ["run", "-it", "--name", "tty", "bb", "sh", "-c", script];
    let mut t = Terminal::open(&args, &home);
    t.expect("ready");
    t.hang_up();
    t.ends();
    let o = elfo(&home, &["wait", "tty"]);
    assert_eq!(o.stdout.trim_ascii(), b"9", "{}", describe(&o));
    let o = elfo(&home, &["cp", "tty:/over", "-"]);
    let tar = String::from_utf8_lossy(&o.stdout);
    assert!(tar.contains("over\n"), "{}", describe(&o));
    assert!(elfo(&home, &["rm", "-f", "tty"]).status.success());
}

fn running(home: &Path) -> bool {
    let o = elfo(home, &["inspect", "-f", "{{.State.Running}}", "tty"]);
    o.stdout.trim_ascii() == b"true"
}

/// The window is closed and the first program has nothing to do with SIGHUP: as with Docker, only
/// the client is gone, and the terminal is there for the next one.
#[test]
fn a_container_outlives_the_window_it_was_started_in() {
    let Some(home) = store("window") else { return };
    let args = ["run", "-it", "--rm", "--name", "tty", "bb"];
    let mut t = Terminal::open(&args, &home);
    t.expect(PROMPT);
    begin(&mut t, "kept=here");
    t.hang_up();
    t.ends();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(running(&home));
    let mut t = Terminal::open(&["attach", "tty"], &home);
    // Nothing is shown again; the shell answers what is typed now.
    std::thread::sleep(Duration::from_millis(1000));
    t.press("echo still=$kept\r");
    t.expect("still=here");
    t.press("exit 6\r");
    assert_eq!(t.ends(), 6, "{}", t.text());
    // `--rm` is for whoever holds the container, not for the client.
    assert!(!elfo(&home, &["inspect", "tty"]).status.success());
}

/// `ctrl-p,ctrl-q`, or what `--detach-keys` says, for `run`, `attach` and `start`: the client ends
/// well and says nothing, and the container goes on.
#[test]
fn the_detach_keys_leave_the_container_running() {
    let Some(home) = store("detach") else { return };
    let mut t = shell(&home);
    // Alone, the first of the keys is one like the others.
    begin(&mut t, "cat -v");
    t.press("\x10x\r");
    t.expect("^Px\r\n^Px");
    t.press("\x04");
    t.expect(PROMPT);
    begin(&mut t, "kept=here");
    t.press("\x10");
    std::thread::sleep(Duration::from_millis(300));
    t.press("\x11");
    assert_eq!(t.ends(), 0, "{}", t.text());
    let shown = t.text();
    assert!(shown.trim_end().ends_with(PROMPT), "{shown:?}");
    assert!(running(&home));
    let o = elfo(&home, &["attach", "tty"]);
    let error = String::from_utf8_lossy(&o.stderr);
    assert!(error.contains("stdin is not a terminal"), "{error}");

    for args in [
        ["attach", "--detach-keys=ctrl-x,x", "tty"],
        ["start", "-ai", "tty"],
    ] {
        let mut t = Terminal::open(&args, &home);
        std::thread::sleep(Duration::from_millis(1000));
        t.press("echo still=$kept\r");
        t.expect("still=here");
        t.press(if args[0] == "start" {
            "\x10\x11"
        } else {
            "\x18x"
        });
        assert_eq!(t.ends(), 0, "{}", t.text());
        assert!(running(&home));
    }
    let o = elfo(&home, &["attach", "--detach-keys=ctrl-1", "tty"]);
    assert_eq!(o.status.code(), Some(1), "{}", describe(&o));

    // Nothing typed reaches it, and `^C` ends this client alone.
    let t = Terminal::open(&["attach", "--no-stdin", "tty"], &home);
    std::thread::sleep(Duration::from_millis(1000));
    t.press("exit\r");
    std::thread::sleep(Duration::from_millis(1000));
    t.press("\x03");
    assert_eq!(t.ends(), 130, "{}", t.text());
    assert!(running(&home));
    let o = elfo(
        &home,
        &[
            "events",
            "--since",
            "1h",
            "--until",
            "0s",
            "--format",
            "{{.Action}}",
        ],
    );
    let events = String::from_utf8_lossy(&o.stdout);
    assert_eq!(events.matches("detach").count(), 3, "{events}");
    assert!(elfo(&home, &["rm", "-f", "tty"]).status.success());
}

/// The command of an `exec -it` goes on without its client, whether that detached or lost its
/// window.
#[test]
fn an_exec_goes_on_without_its_client() {
    let Some(home) = store("left") else { return };
    for close in [false, true] {
        let mut t = second_shell(&home);
        begin(&mut t, "sleep 2; echo so far; echo made > /made; sleep 60");
        if close {
            t.hang_up();
            t.ends();
        } else {
            t.press("\x10\x11");
            assert_eq!(t.ends(), 0, "{}", t.text());
        }
        let o = elfo(
            &home,
            &["exec", "tty", "sh", "-c", "sleep 4; cat /made; ps"],
        );
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(out.starts_with("made\n"), "{close}: {}", describe(&o));
        assert!(out.contains("sleep 60"), "{close}: {out}");
        assert!(elfo(&home, &["rm", "-f", "tty"]).status.success());
    }
}

/// `^C` in the window of an `attach` without a terminal is a signal for the container, or with
/// `--sig-proxy=false` the end of the client. The same goes for `run`.
#[test]
fn signals_go_to_the_container_unless_told_not_to() {
    let Some(home) = store("proxy") else { return };
    let script = "trap 'echo told; exit 3' INT; echo ready; while :; do sleep 0.1; done";
    let program = ["--name", "tty", "bb", "sh", "-c", script];
    let o = elfo(&home, &[&["run", "-d"], &program[..]].concat());
    assert!(o.status.success(), "{}", describe(&o));
    let logs = || String::from_utf8_lossy(&elfo(&home, &["logs", "tty"]).stdout).into_owned();
    while !logs().contains("ready") {
        std::thread::sleep(Duration::from_millis(100));
    }
    let t = Terminal::open(&["attach", "--sig-proxy=false", "tty"], &home);
    std::thread::sleep(Duration::from_millis(1500));
    t.press("\x03");
    assert_eq!(t.ends(), 130, "{}", t.text());
    assert!(running(&home));
    let mut t = Terminal::open(&["attach", "tty"], &home);
    std::thread::sleep(Duration::from_millis(1500));
    t.press("\x03");
    t.expect("told");
    assert_eq!(t.ends(), 3, "{}", t.text());
    assert!(elfo(&home, &["rm", "-f", "tty"]).status.success());

    let run = [&["run", "--sig-proxy=false"], &program[..]].concat();
    let mut t = Terminal::open(&run, &home);
    t.expect("ready");
    t.press("\x03");
    assert_eq!(t.ends(), 130, "{}", t.text());
    assert!(running(&home));
    assert!(elfo(&home, &["rm", "-f", "tty"]).status.success());
}
