//! A frontend named by `# syntax=`: it runs as a container and builds through the gateway API.

mod common;
use common::{describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .output()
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
