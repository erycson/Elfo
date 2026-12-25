//! `x-elfo-gui`: Wayland and X11 programs in the container draw in windows of Windows (kept
//! hidden here, with `ELFO_GUI_HIDDEN`).

mod common;

use common::{InTime, describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// An image with busybox and `program`, and the file that runs it with `--gui`. Returns the
/// directory and that file; none without busybox.
fn image(program: &str) -> Option<(PathBuf, PathBuf)> {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("skipping: run fixtures/alpine/fetch.ps1");
        return None;
    }
    // Each test has its own, as they run at the same time.
    let test = std::thread::current()
        .name()
        .unwrap_or_default()
        .to_string();
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-gui-{program}-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    std::fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    let from = fixture(&format!("musl/{program}"));
    std::fs::copy(from, tmp.join("rootfs/bin").join(program)).unwrap();
    std::fs::write(
        tmp.join("build.yml"),
        "services:\n  app:\n    entrypoint: /bin/busybox\n",
    )
    .unwrap();
    std::fs::write(
        tmp.join("run.yml"),
        "services:\n  app:\n    image: app.tar\n    x-elfo-gui: true\n",
    )
    .unwrap();
    let loader = env!("CARGO_BIN_EXE_elfo");
    let b = Command::new(loader)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output_in_time()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let run = tmp.join("run.yml");
    Some((tmp, run))
}

/// Runs a shell line in a container of the image, its windows hidden.
fn run(compose: &Path, line: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .env("ELFO_GUI_HIDDEN", "1")
        .args(["run", "-f"])
        .arg(compose)
        .args(["sh", "-c", line])
        .output_in_time()
        .unwrap()
}

#[test]
fn a_wayland_program_gets_its_frames() {
    let Some((tmp, compose)) = image("wayland") else {
        return;
    };
    // Twice from a shell: the program is the child of a fork, where the DLLs of windows must
    // not have been loaded.
    let r = run(
        &compose,
        "/bin/wayland 3; /bin/wayland 8 copy 'from one program'; /bin/wayland 8 paste; /bin/wayland 8 copy words 'a picture'; /bin/wayland 8 paste image/png; /bin/wayland 0 drag 'from here to there'; /bin/wayland 0 lock; /bin/wayland 3 view bad; /bin/wayland 3 view; echo st=$?",
    );
    let text = String::from_utf8_lossy(&r.stdout);
    for line in [
        "keymap 1 1",
        "shown 640 400",
        "frames 3 0",
        "frames 8 0",
        "enter 0 0",
        "sent 0 0",
        "pasted [from one program]",
        "pasted [a picture]",
        "drag enter 1 0",
        "action 2 0",
        "performed 0 0",
        "dragged [from here to there]",
        "finished 0 0",
        "relative 5 -3",
        "logical 1",
        "output elfo-0",
        "viewport outside the buffer",
        "st=0",
    ] {
        assert!(text.contains(line), "{line}: {}", describe(&r));
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn an_x11_program_draws_and_uses_the_clipboard() {
    let Some((tmp, compose)) = image("x11") else {
        return;
    };
    let r = run(
        &compose,
        "/bin/x11 draw; /bin/x11 shape; /bin/x11 fixes; /bin/x11 randr; /bin/x11 glx; /bin/x11 lock; /bin/x11 copy 'from an X program'; /bin/x11 paste; /bin/x11 copy 'other words' 'a drawing'; /bin/x11 paste image/png; /bin/x11 paste; echo st=$?",
    );
    let text = String::from_utf8_lossy(&r.stdout);
    for line in [
        "mapped 200",
        "fill 0000ff ffffff",
        "text 1",
        "shm 123456 ffffff",
        "render 891aab",
        "glyph ffffff 123456",
        "triangle 000000 1",
        "key 4 1",
        "notify 1 0 0 30 1",
        "cut 000000 ffffff 000000",
        "extents 1 0 30 30",
        "left 1 20 20 10",
        "mask 000000 ffffff",
        "input 0",
        "whole 000000",
        "fixes 5",
        "region 150 0 0 15 15",
        "owner 0 1",
        "owner 0 0",
        "cursor 1",
        "warp 20 30",
        "randr 1.5",
        "resources 1 1 1",
        "output 0 elfo-0",
        "crtc 1",
        "changed 800 600",
        "geometry 800 600",
        "glx 1.4",
        "configs 12 1",
        "drawable 3 1",
        "raw 5 -3",
        "confined 5 -3",
        "copied 0",
        "pasted [from an X program]",
        "pasted [a drawing]",
        "pasted [other words]",
        "st=0",
    ] {
        assert!(text.contains(line), "{line}: {}", describe(&r));
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// What is dragged from Windows reaches the programs: files are written in the container, and
/// text goes as it is.
#[test]
fn files_and_text_are_dropped_on_programs() {
    for program in ["x11", "wayland"] {
        let Some((tmp, compose)) = image(program) else {
            return;
        };
        let folder = tmp.join("from windows");
        std::fs::create_dir_all(folder.join("d")).unwrap();
        std::fs::write(folder.join("a b.txt"), "first file\n").unwrap();
        std::fs::write(folder.join("d/inner"), "second file\n").unwrap();
        let drop = |wanted: String, kind: &str| {
            let take = match program {
                "x11" => format!("/bin/x11 drop {kind}"),
                _ => format!("/bin/wayland 8 drop {kind}"),
            };
            Command::new(env!("CARGO_BIN_EXE_elfo"))
                .env("ELFO_GUI_HIDDEN", "1")
                .env("ELFO_GUI_DROP", wanted)
                .args(["run", "-f"])
                .arg(&compose)
                .args([
                    "sh",
                    "-c",
                    &format!("{take}; busybox cat /tmp/.elfo-drop/1/*.txt /tmp/.elfo-drop/1/d/*"),
                ])
                .output_in_time()
                .unwrap()
        };
        let files = format!(
            "{}|{}",
            folder.join("a b.txt").display(),
            folder.join("d").display()
        );
        let r = drop(files, "text/uri-list");
        let text = String::from_utf8_lossy(&r.stdout);
        for line in [
            "file:///tmp/.elfo-drop/1/a%20b.txt",
            "file:///tmp/.elfo-drop/1/d",
            "first file",
            "second file",
        ] {
            assert!(text.contains(line), "{line}: {}", describe(&r));
        }
        let kind = match program {
            "x11" => "UTF8_STRING",
            _ => "text/plain",
        };
        let r = drop("text:dragged words".into(), kind);
        let text = String::from_utf8_lossy(&r.stdout);
        assert!(text.contains("dropped [dragged words]"), "{}", describe(&r));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

/// A drag goes from a program of one protocol to one of the other, both ways.
#[test]
fn drags_cross_between_wayland_and_x11() {
    let Some((tmp, compose)) = image("wayland") else {
        return;
    };
    std::fs::copy(fixture("musl/x11"), tmp.join("rootfs/bin/x11")).unwrap();
    let b = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output_in_time()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let go = |over: &str, line: &str| {
        let r = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .env("ELFO_GUI_HIDDEN", "1")
            .env("ELFO_GUI_DRAG_OVER", over)
            .args(["run", "-f"])
            .arg(&compose)
            .args(["sh", "-c", line])
            .output_in_time()
            .unwrap();
        (
            String::from_utf8_lossy(&r.stdout).into_owned(),
            describe(&r),
        )
    };
    let (text, all) = go(
        "any",
        "/bin/x11 drop UTF8_STRING & busybox sleep 2; /bin/wayland 0 drag 'from Wayland to X'; wait",
    );
    for line in [
        "action 1 0",
        "performed 0 0",
        "dropped [from Wayland to X]",
        "finished 0 0",
    ] {
        assert!(text.contains(line), "{line}: {all}");
    }
    let (text, all) = go(
        "wayland",
        "/bin/wayland 0 take text/plain & busybox sleep 2; /bin/x11 drag 'from X to Wayland'; wait",
    );
    for line in ["accepted", "dropped [from X to Wayland]", "finished"] {
        assert!(text.contains(line), "{line}: {all}");
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// What a program drags out of the windows is copied to Windows: a folder with what it holds.
#[test]
fn files_are_dragged_out_of_programs() {
    for program in ["x11", "wayland"] {
        let Some((tmp, compose)) = image(program) else {
            return;
        };
        let home = tmp.join("home");
        let take = match program {
            "x11" => "/bin/x11 dragout",
            _ => "/bin/wayland 0 drag",
        };
        let line = format!(
            "busybox mkdir -p '/tmp/a b/in' && echo content > '/tmp/a b/in/f' && {take} 'file:///tmp/a%20b'"
        );
        let r = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .env("ELFO_HOME", &home)
            .env("ELFO_GUI_HIDDEN", "1")
            .env("ELFO_GUI_DRAG_OUT", "1")
            .args(["run", "-f"])
            .arg(&compose)
            .args(["sh", "-c", &line])
            .output_in_time()
            .unwrap();
        let staged: Vec<PathBuf> = std::fs::read_dir(home.join("drag"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().join("a b/in/f"))
            .collect();
        let content = staged.first().and_then(|p| std::fs::read(p).ok());
        assert_eq!(
            content.as_deref(),
            Some(&b"content\n"[..]),
            "{}",
            describe(&r)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
