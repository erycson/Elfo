use std::process::Command;

fn elfo(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .output()
        .expect("run elfo");
    (
        out.status.code().expect("exit code"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn version_is_printed_as_docker_does() {
    for flag in ["--version", "-v"] {
        let (code, out, _) = elfo(&[flag]);
        assert_eq!(code, 0);
        assert_eq!(out, format!("Elfo version {}\n", env!("CARGO_PKG_VERSION")));
    }
}

#[test]
fn help_lists_the_commands() {
    for args in [&[][..], &["--help"], &["-h"], &["help"]] {
        let (code, out, _) = elfo(args);
        assert_eq!(code, 0, "{args:?}");
        assert!(
            out.contains("Usage: elfo") && out.contains("\n  run "),
            "{out}"
        );
    }
}

#[test]
fn a_command_has_its_own_help() {
    let cases: [(&[&str], &str); 4] = [
        (&["run", "--help"], "run"),
        (&["help", "run"], "run"),
        (&["container", "run", "--help"], "run"),
        (&["ps", "--help"], "ps"),
    ];
    for (args, command) in cases {
        let (code, out, err) = elfo(args);
        assert_eq!(code, 0, "{args:?}: {err}");
        assert!(out.starts_with(&format!("Usage: elfo {command} ")), "{out}");
    }
}

#[test]
fn an_unknown_command_is_named() {
    let (code, _, err) = elfo(&["nothing-like-this"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("'nothing-like-this' is not an elfo command"),
        "{err}"
    );
}

#[test]
fn the_help_of_a_command_lists_its_options() {
    let (_, out, _) = elfo(&["run", "--help"]);
    assert!(
        out.contains("  -e, --env VALUE\n") && out.contains("      --rm\n"),
        "{out}"
    );
    for args in [
        &["volume", "create", "--help"][..],
        &["image", "prune", "--help"],
        &["help", "system", "df"],
    ] {
        let (code, out, err) = elfo(args);
        assert!(
            code == 0 && out.contains("\nOptions:\n"),
            "{args:?}: {out}{err}"
        );
    }
}
