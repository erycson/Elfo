//! A frontend named by `# syntax=`: it runs as a container and builds through the gateway API.

mod common;
use common::{InTime, describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .output_in_time()
        .expect("run the loader")
}

fn folder(name: &str) -> PathBuf {
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create the folder");
    p
}

#[test]
fn a_syntax_frontend_builds_the_image() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let home = folder("home-frontend");
    let (front, base, app) = (folder("fe-front"), folder("fe-base"), folder("fe-app"));
    std::fs::copy(fixture("musl/frontend"), front.join("frontend")).expect("copy");
    std::fs::write(
        front.join("Dockerfile"),
        "FROM scratch\nCOPY frontend /frontend\nENTRYPOINT [\"/frontend\"]\n",
    )
    .expect("write");
    std::fs::copy(busybox, base.join("busybox")).expect("copy");
    std::fs::write(
        base.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\n",
    )
    .expect("write");
    std::fs::write(
        app.join("Dockerfile"),
        "# syntax=test/frontend\nits own words\n",
    )
    .expect("write");
    std::fs::write(app.join("token"), "s3cret").expect("write");
    for (name, ctx) in [("test/frontend", &front), ("bb", &base)] {
        let o = elfo(&home, &["build", "-q", "-t", name, &ctx.to_string_lossy()]);
        assert!(o.status.success(), "{}", describe(&o));
    }
    let secret = format!("id=token,src={}", app.join("token").display());
    for _ in 0..2 {
        let o = elfo(
            &home,
            &[
                "build",
                "-t",
                "made",
                "--build-arg",
                "GREETING=ola",
                "--secret",
                &secret,
                &app.to_string_lossy(),
            ],
        );
        assert!(o.status.success(), "{}", describe(&o));
        let o = elfo(&home, &["run", "--rm", "made"]);
        assert_eq!(
            String::from_utf8_lossy(&o.stdout),
            "ola s3cret\nroot\nmerged\n# syntax=test/frontend\nits own words\n",
            "{}",
            describe(&o)
        );
    }
    for p in [home, front, base, app] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// Docker's own frontend, the most common syntax line. Skipped unless the image was saved by
/// `fixtures/frontend/fetch.ps1` (it comes from Docker Hub).
#[test]
fn the_dockerfile_frontend_of_docker_builds_the_image() {
    let (busybox, saved) = (
        fixture("alpine/busybox"),
        fixture("frontend/dockerfile.tar"),
    );
    if !busybox.is_file() || !saved.is_file() {
        return;
    }
    let home = folder("home-dockerfile");
    let (base, app) = (folder("df-base"), folder("df-app"));
    let load = elfo(&home, &["load", "-i", &saved.to_string_lossy()]);
    assert!(load.status.success(), "{}", describe(&load));
    std::fs::copy(busybox, base.join("busybox")).expect("copy");
    std::fs::write(
        base.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\n",
    )
    .expect("write");
    let o = elfo(&home, &["build", "-q", "-t", "bb", &base.to_string_lossy()]);
    assert!(o.status.success(), "{}", describe(&o));
    std::fs::create_dir(app.join("sub")).expect("folder");
    std::fs::write(app.join("sub/f.txt"), "bound\n").expect("write");
    std::fs::write(app.join("token"), "s3cret\n").expect("write");
    std::fs::write(
        app.join("Dockerfile"),
        r#"# syntax=docker/dockerfile:1
FROM bb
ARG NAME
WORKDIR /w
RUN ["/bin/busybox","sh","-c","echo hello $NAME > hello"]
RUN --mount=type=secret,id=tok ["/bin/busybox","sh","-c","/bin/busybox cat /run/secrets/tok > tok"]
RUN --mount=type=cache,target=/c ["/bin/busybox","sh","-c","echo cached > /c/x"]
RUN --mount=type=bind,source=sub,target=/b ["/bin/busybox","sh","-c","/bin/busybox cat /b/f.txt > bound"]
SHELL ["/bin/busybox","sh","-c"]
COPY --chmod=600 <<EOT inline
inline text
EOT
HEALTHCHECK CMD true
CMD /bin/busybox cat hello tok bound inline
"#,
    )
    .expect("write");
    let secret = format!("id=tok,src={}", app.join("token").display());
    let build = |extra: &[&str]| {
        let mut args = vec!["build", "-t", "made", "--secret", &secret];
        args.extend_from_slice(&["--build-arg", "NAME=elfo"]);
        args.extend_from_slice(extra);
        let context = app.to_string_lossy();
        args.push(&context);
        elfo(&home, &args)
    };
    // Made from the cache, the same build is the same image.
    let id = || {
        let o = build(&["-q"]);
        assert!(o.status.success(), "{}", describe(&o));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    assert_eq!(id(), id());
    // What the runtime writes for a command is not part of its layer.
    let saved = app.join("made.tar");
    let o = elfo(&home, &["save", "-o", &saved.to_string_lossy(), "made"]);
    assert!(o.status.success(), "{}", describe(&o));
    let bytes = std::fs::read(&saved).expect("read");
    // A member of a layer starts a block of the archive with its name.
    assert!(!bytes.chunks(512).any(|b| b.starts_with(b"etc/hosts\0")));
    for extra in [&[][..], &["--no-cache"]] {
        let o = build(extra);
        assert!(o.status.success(), "{}", describe(&o));
        let o = elfo(&home, &["run", "--rm", "made"]);
        assert_eq!(
            String::from_utf8_lossy(&o.stdout),
            "hello elfo\ns3cret\nbound\ninline text\n",
            "{}",
            describe(&o)
        );
    }
    let o = elfo(&home, &["inspect", "made"]);
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("CMD-SHELL"),
        "{}",
        describe(&o)
    );
    let o = build(&["--call=targets"]);
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("(default)"),
        "{}",
        describe(&o)
    );
    let o = build(&["--call=check"]);
    assert!(o.status.success(), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stdout).starts_with("Check complete, no warnings found."),
        "{}",
        describe(&o)
    );
    // The labs frontend asks for CDI devices: the service has to say it takes them.
    let images = elfo(&home, &["images"]);
    if String::from_utf8_lossy(&images.stdout).contains("1-labs") {
        for (required, ok) in [("false", true), ("true", false)] {
            std::fs::write(
                app.join("Dockerfile"),
                format!(
                    "# syntax=docker/dockerfile:1-labs\nFROM bb\n\
                     RUN --device=vendor.com/thing=1,required={required} [\"/bin/busybox\",\"true\"]\n"
                ),
            )
            .expect("write");
            let o = build(&["--no-cache"]);
            assert_eq!(o.status.success(), ok, "{}", describe(&o));
            assert!(
                ok || String::from_utf8_lossy(&o.stderr).contains("unresolvable CDI devices"),
                "{}",
                describe(&o)
            );
        }
    }
    for folder in [home, base, app] {
        let _ = std::fs::remove_dir_all(folder);
    }
}
