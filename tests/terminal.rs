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
