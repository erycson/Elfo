//! The environment and the working folder of the processes of a container, as Docker gives them.

mod common;
use common::{InTime, describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const PATH: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader")
}

fn ok(home: &Path, args: &[&str]) -> String {
    let o = elfo(home, args);
    assert!(o.status.success(), "{args:?}: {}", describe(&o));
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// The variables printed, sorted.
fn vars(text: &str) -> Vec<String> {
    let mut v: Vec<String> = text
        .lines()
        .map(|l| l.trim_end_matches('\r').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    v.sort();
    v
}

fn expected(list: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = list.iter().map(|s| (*s).to_string()).collect();
    v.sort();
    v
}

/// A store with the image `env:1`, or `None` without the busybox binary.
fn image(label: &str, extra: &str) -> Option<(PathBuf, PathBuf)> {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return None;
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfogap-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("passwd"),
        "root:x:0:0:root:/root:/bin/sh\napp:x:1000:1000::/home/app:/bin/sh\n",
    )
    .expect("write");
    let file = format!(
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY busybox /bin/env\n\
         COPY busybox /bin/sleep\nCOPY passwd /etc/passwd\nENV FOO=image\n{extra}"
    );
    std::fs::write(ctx.join("Dockerfile"), file).expect("write");
    ok(
        &home,
        &["build", "-t", "env:1", ctx.to_str().expect("utf8")],
    );
    Some((root, home))
}

#[test]
fn environment_of_run_exec_health_and_build() {
    // `RUN` of BuildKit: the image's variables, `PATH` and `HOME`.
    let Some((root, home)) = image(
        "env",
        "RUN env > /run-env\nUSER app\nRUN env > /home-env 2>/dev/null || env\n",
    ) else {
        return;
    };
    let built = ok(
        &home,
        &[
            "run",
            "--rm",
            "env:1",
            "sh",
            "-c",
            "while read l; do echo $l; done < /run-env",
        ],
    );
    assert_eq!(
        vars(&built),
        expected(&[PATH, "FOO=image", "HOME=/root", "PWD=/", "SHLVL=1"])
    );

    let run = |args: &[&str]| {
        let mut all = vec!["run", "--rm", "--hostname", "h"];
        all.extend(args);
        all.extend(["env:1", "env"]);
        vars(&ok(&home, &all))
    };
    let app = "HOME=/home/app";
    assert_eq!(run(&[]), expected(&[PATH, "HOSTNAME=h", "FOO=image", app]));
    assert_eq!(
        run(&["-u", "root", "-e", "FOO=flag", "-e", "TERM=dumb"]),
        expected(&[PATH, "HOSTNAME=h", "FOO=flag", "TERM=dumb", "HOME=/root"])
    );
    // A user without an entry has `/`; `-t` brings `TERM`; an empty `HOME` is filled.
    assert_eq!(
        run(&["-u", "4242", "-t", "-e", "HOME="]),
        expected(&[PATH, "HOSTNAME=h", "FOO=image", "TERM=xterm", "HOME=/"])
    );
    assert_eq!(
        run(&["-e", "HOME=/x", "-e", "PATH=/bin", "-e", "OS=linux"]),
        expected(&[
            "PATH=/bin",
            "HOSTNAME=h",
            "FOO=image",
            "HOME=/x",
            "OS=linux"
        ])
    );

    // `exec` has the container's variables, the home of its own user and `TERM` of its own tty.
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "elfogap-env",
            "--hostname",
            "h",
            "-t",
            "-e",
            "BAR=1",
            "--health-cmd",
            "env > /probe",
            "--health-interval",
            "1s",
            "env:1",
            "sleep",
            "60",
        ],
    );
    let exec = |args: &[&str]| {
        let mut all = vec!["exec"];
        all.extend(args);
        all.extend(["elfogap-env", "env"]);
        vars(&ok(&home, &all))
    };
    let base = [PATH, "HOSTNAME=h", "FOO=image", "BAR=1"];
    let with = |more: &[&str]| expected(&[&base[..], more].concat());
    assert_eq!(exec(&[]), with(&[app]));
    assert_eq!(exec(&["-u", "root"]), with(&["HOME=/root"]));
    assert_eq!(exec(&["-u", "4242", "-t"]), with(&["HOME=/", "TERM=xterm"]));
    // The health check is configured like the container, and has no terminal.
    let mut probe = Vec::new();
    for _ in 0..100 {
        let o = elfo(
            &home,
            &[
                "exec",
                "elfogap-env",
                "sh",
                "-c",
                "while read l; do echo $l; done < /probe",
            ],
        );
        probe = vars(&String::from_utf8_lossy(&o.stdout));
        if o.status.success() && !probe.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    // The shell of the check adds its own.
    probe.retain(|v| !v.starts_with("PWD=") && !v.starts_with("SHLVL="));
    assert_eq!(probe, with(&[app]));
    ok(&home, &["rm", "-f", "elfogap-env"]);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn working_folder_is_made_and_exec_refuses_a_missing_one() {
    let Some((root, home)) = image("workdir", "USER app\nWORKDIR /image/dir\n") else {
        return;
    };
    let pwd = |flags: &[&str]| {
        let mut all = vec!["run", "--rm"];
        all.extend(flags);
        all.extend(["env:1", "sh", "-c", "pwd"]);
        ok(&home, &all).trim().to_string()
    };
    assert_eq!(pwd(&[]), "/image/dir");
    assert_eq!(pwd(&["-w", "/a/b/../c"]), "/a/c");
    assert_eq!(pwd(&["--read-only", "-w", "/new"]), "/new");
    let o = elfo(&home, &["run", "--rm", "-w", "/etc/passwd", "env:1", "env"]);
    assert!(!o.status.success(), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("Cannot mkdir: /etc/passwd is not a directory"),
        "{}",
        describe(&o)
    );
    // Made by the daemon: `root:root` and 0755, whoever the container runs as.
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "elfogap-workdir",
            "-w",
            "/made/here",
            "env:1",
            "sleep",
            "60",
        ],
    );
    let stat = ok(
        &home,
        &[
            "exec",
            "elfogap-workdir",
            "/bin/busybox",
            "stat",
            "-c",
            "%u:%g %a",
            "/made",
            "/made/here",
        ],
    );
    assert_eq!(vars(&stat), expected(&["0:0 755", "0:0 755"]));
    for (dir, why, code) in [
        ("/missing", "no such file or directory", 127),
        ("/etc/passwd", "not a directory", 127),
    ] {
        let o = elfo(&home, &["exec", "-w", dir, "elfogap-workdir", "env"]);
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(code), "{dir}: {}", describe(&o));
        assert!(
            err.contains(&format!(
                "chdir to cwd (\"{dir}\") set in config.json failed: {why}"
            )),
            "{dir}: {}",
            describe(&o)
        );
    }
    ok(&home, &["rm", "-f", "elfogap-workdir"]);

    // `working_dir` of compose.
    let file = root.join("compose.yaml");
    std::fs::write(
        &file,
        "name: elfogap-wd\nservices:\n  a:\n    image: env:1\n    working_dir: /from/compose\n    \
         command: [sh, -c, pwd]\n",
    )
    .expect("write");
    let file = file.to_str().expect("utf8");
    let out = ok(&home, &["compose", "-f", file, "run", "--rm", "a"]);
    assert_eq!(out.trim(), "/from/compose");
    let _ = elfo(&home, &["compose", "-f", file, "down"]);
    let _ = std::fs::remove_dir_all(root);
}
