//! The build cache goes both ways between Elfo and a real BuildKit (`type=local`). Skipped
//! without Docker and the image `moby/buildkit:buildx-stable-1`; the base image and the
//! Dockerfile frontend come from Docker Hub.

#[allow(dead_code)]
mod common;
use common::describe;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BUILDKIT: &str = "moby/buildkit:buildx-stable-1";
/// The frontend Elfo pins for a build with a cache.
const FRONTEND: &str = "docker/dockerfile:1.29.0";

fn docker(args: &[&str]) -> Output {
    Command::new("docker")
        .args(args)
        // Git's shell would rewrite the paths inside the container.
        .env("MSYS_NO_PATHCONV", "1")
        .output()
        .expect("run docker")
}

/// The BuildKit of this test, removed at the end.
struct Daemon(String);

impl Daemon {
    fn start() -> Option<Daemon> {
        let there = Command::new("docker")
            .args(["image", "inspect", BUILDKIT])
            .output()
            .is_ok_and(|o| o.status.success());
        if !there {
            return None;
        }
        let name = format!("elfo-cache-test-{}", std::process::id());
        let o = docker(&["run", "-d", "--privileged", "--name", &name, BUILDKIT]);
        assert!(o.status.success(), "{}", describe(&o));
        let daemon = Daemon(name);
        for _ in 0..100 {
            if daemon.sh("buildctl debug workers").status.success() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Some(daemon)
    }

    fn sh(&self, script: &str) -> Output {
        docker(&["exec", &self.0, "sh", "-c", script])
    }

    fn copy_in(&self, from: &Path, to: &str) {
        let o = docker(&["cp", &from.to_string_lossy(), &format!("{}:{to}", self.0)]);
        assert!(o.status.success(), "{}", describe(&o));
    }

    /// One build of `/ctx` from nothing; the progress of BuildKit.
    fn build(&self, more: &str) -> String {
        let o = self.sh(&format!(
            "buildctl prune >/dev/null && buildctl build --progress=plain --frontend gateway.v0 \
             --opt source={FRONTEND} --local context=/ctx --local dockerfile=/ctx {more}"
        ));
        assert!(o.status.success(), "{}", describe(&o));
        String::from_utf8_lossy(&o.stderr).into_owned()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", &self.0]);
    }
}

fn folder(name: &str) -> PathBuf {
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create the folder");
    p
}

fn elfo(home: &Path, args: &[&str]) -> Output {
    let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .env_remove("ELFO_CACHE_FRONTEND")
        .output()
        .expect("run the loader");
    assert!(o.status.success(), "{}", describe(&o));
    o
}

/// The steps of the Dockerfile the progress of BuildKit does not show as cached.
fn ran(progress: &str) -> Vec<&str> {
    let lines: Vec<&str> = progress.lines().collect();
    lines
        .iter()
        .filter_map(|l| l.split_once(" [").filter(|(id, _)| id.starts_with('#')))
        // `[2/5] RUN …` and `[build 2/5] RUN …`, not `[internal] …`.
        .filter(|(_, step)| step.split(']').next().is_some_and(|of| of.contains('/')))
        .filter(|(_, step)| !step.contains("] FROM "))
        .filter(|(id, _)| !lines.contains(&format!("{id} CACHED").as_str()))
        .map(|(_, step)| step)
        .collect()
}

#[test]
fn the_build_cache_goes_to_buildkit_and_back() {
    let Some(daemon) = Daemon::start() else {
        return;
    };
    let ctx = folder("ctx-bk");
    std::fs::create_dir_all(ctx.join("sub")).expect("create");
    std::fs::write(ctx.join("a.txt"), "alpha\n").expect("write");
    std::fs::write(ctx.join("sub/b.txt"), "beta\n").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM alpine:3.20 AS build\nRUN adduser -D worker\nWORKDIR /w\n\
         COPY --chown=worker:worker *.txt ./c/\nCOPY sub ./sub\n\
         RUN cat c/a.txt sub/b.txt > out && head -c 16 /dev/urandom | od -x >> out\n\
         FROM alpine:3.20\nCOPY --from=build /w /w\nRUN cat /w/out > /final\n",
    )
    .expect("write");
    daemon.copy_in(&ctx, "/ctx");
    // The modes the files have for Elfo: a client on Windows would send them as programs.
    let o = daemon
        .sh("find /ctx -type f -exec chmod 644 {} + && find /ctx -type d -exec chmod 755 {} +");
    assert!(o.status.success(), "{}", describe(&o));
    let context = ctx.to_str().expect("utf8");
    let out = folder("cache-bk");

    // Elfo writes, BuildKit runs no step.
    let ours = out.join("elfo");
    let to = format!("type=local,dest={},mode=max", ours.display());
    let home = folder("home-bk-1");
    elfo(
        &home,
        &["build", "-q", "-t", "one", "--cache-to", &to, context],
    );
    daemon.copy_in(&ours, "/from-elfo");
    let progress = daemon.build("--import-cache type=local,src=/from-elfo");
    assert!(progress.contains("CACHED"), "{progress}");
    assert_eq!(ran(&progress), Vec::<&str>::new(), "{progress}");

    // BuildKit writes, Elfo has its result: the random bytes of the RUN are the same.
    daemon
        .build("--export-cache type=local,dest=/from-bk,mode=max --output type=local,dest=/result");
    let theirs = out.join("buildkit");
    for (from, to) in [("/from-bk", &theirs), ("/result/final", &out.join("final"))] {
        let o = docker(&["cp", &format!("{}:{from}", daemon.0), &to.to_string_lossy()]);
        assert!(o.status.success(), "{}", describe(&o));
    }
    let from = format!("type=local,src={}", theirs.display());
    let home2 = folder("home-bk-2");
    let o = elfo(
        &home2,
        &["build", "-t", "two", "--cache-from", &from, context],
    );
    let said = String::from_utf8_lossy(&o.stderr).into_owned();
    let got = elfo(&home2, &["run", "--rm", "two", "cat", "/final"]);
    assert_eq!(
        String::from_utf8_lossy(&got.stdout),
        std::fs::read_to_string(out.join("final")).expect("read"),
        "{said}"
    );

    // A changed file is a miss, not the old result.
    std::fs::write(ctx.join("a.txt"), "changed\n").expect("write");
    elfo(
        &home2,
        &["build", "-q", "-t", "three", "--cache-from", &from, context],
    );
    let got = elfo(&home2, &["run", "--rm", "three", "cat", "/final"]);
    assert!(
        String::from_utf8_lossy(&got.stdout).starts_with("changed\n"),
        "{}",
        describe(&got)
    );
    for p in [ctx, out, home, home2] {
        let _ = std::fs::remove_dir_all(p);
    }
}
