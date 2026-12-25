//! The build cache goes both ways between Elfo and a real BuildKit (`type=local`, and `type=gha`
//! against a mock of the service). Skipped without Docker and the image `moby/buildkit:buildx-stable-1`; the base image and the
//! Dockerfile frontend come from Docker Hub.

#[allow(dead_code)]
mod common;
use common::InTime;
#[path = "common/gha.rs"]
mod gha;

use common::describe;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const BUILDKIT: &str = "moby/buildkit:buildx-stable-1";
/// The frontend Elfo pins for a build with a cache.
const FRONTEND: &str = "docker/dockerfile:1.29.0";

/// The `docker` client, in a console nobody sees: it never opens a window.
fn docker_command() -> Command {
    let mut command = Command::new("docker");
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    command
}

fn docker(args: &[&str]) -> Output {
    docker_command()
        .args(args)
        // Git's shell would rewrite the paths inside the container.
        .env("MSYS_NO_PATHCONV", "1")
        .output_in_time()
        .expect("run docker")
}

/// The BuildKit of this test, removed at the end.
struct Daemon(String);

impl Daemon {
    fn start() -> Option<Daemon> {
        let there = docker_command()
            .args(["image", "inspect", BUILDKIT])
            .output_in_time()
            .is_ok_and(|o| o.status.success());
        if !there {
            return None;
        }
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "elfo-cache-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let o = docker(&[
            "run",
            "-d",
            "--privileged",
            "--add-host",
            "host.docker.internal:host-gateway",
            "--name",
            &name,
            BUILDKIT,
        ]);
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
        .output_in_time()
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
        .filter(|(_, step)| {
            // A step with a git source has a second vertex, which only asks the repository.
            !lines.iter().any(|l| {
                l.split_once(" [").is_some_and(|(id, other)| {
                    other == *step && lines.contains(&format!("{id} CACHED").as_str())
                })
            })
        })
        .map(|(_, step)| step)
        .collect()
}

/// A build of several stages whose last `RUN` cannot make the same bytes twice.
fn context(name: &str) -> PathBuf {
    let ctx = folder(name);
    std::fs::create_dir_all(ctx.join("sub")).expect("create");
    std::fs::write(ctx.join("a.txt"), "alpha\n").expect("write");
    std::fs::write(ctx.join("sub/b.txt"), "beta\n").expect("write");
    std::fs::create_dir_all(ctx.join("tree/in/deep")).expect("create");
    std::fs::write(ctx.join("tree/in/deep/c.txt"), "gamma\n").expect("write");
    std::fs::write(ctx.join("tree/in/d.log"), "delta\n").expect("write");
    std::fs::write(ctx.join("tree/e.txt"), "epsilon\n").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM alpine:3.20 AS build\nRUN adduser -D worker\nWORKDIR /w\n\
         COPY --chown=worker:worker *.txt ./c/\nCOPY sub ./sub\n\
         COPY --exclude=**/*.log tree ./some\n\
         COPY --exclude=in tree ./less\n\
         COPY --parents tree/in/deep/c.txt ./full/\n\
         COPY --parents tree/./in/*.log ./pivot/\n\
         COPY --parents --exclude=**/*.log tree ./kept/\n\
         RUN cat c/a.txt sub/b.txt > out && find some less full pivot kept | sort >> out && head -c 16 /dev/urandom | od -x >> out\n\
         FROM alpine:3.20\nCOPY --from=build /w /w\nCOPY --from=build --parents /w/./s*/*.txt /picked/\n\
         RUN cat /w/out > /final && find /picked | sort >> /final\n",
    )
    .expect("write");
    ctx
}

impl Daemon {
    /// The context as `/ctx`, with the modes a `docker` client on Windows gives the files.
    fn take_context(&self, ctx: &Path) {
        self.copy_in(ctx, "/ctx");
    }
}

#[test]
fn the_build_cache_goes_to_buildkit_and_back() {
    let Some(daemon) = Daemon::start() else {
        return;
    };
    let ctx = context("ctx-bk");
    daemon.take_context(&ctx);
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

#[test]
fn the_gha_cache_goes_to_buildkit_and_back() {
    let Some(daemon) = Daemon::start() else {
        return;
    };
    let ctx = context("ctx-gha");
    daemon.take_context(&ctx);
    let store: Arc<Mutex<gha::Store>> = Arc::default();
    let port = gha::start(store.clone());
    let context = ctx.to_str().expect("utf8");
    let token = gha::TOKEN;
    // Both versions of the service.
    for url in ["url_v2", "url"] {
        let spec = |host: &str, scope: &str| {
            format!("type=gha,{url}=http://{host}:{port}/,token={token},scope={url}-{scope}")
        };
        let inside = |scope: &str| spec("host.docker.internal", scope);
        let out = folder(&format!("gha-{url}"));

        // Elfo writes, BuildKit runs no step.
        let home = folder(&format!("home-gha-1-{url}"));
        let to = format!("{},mode=max", spec("127.0.0.1", "ours"));
        elfo(
            &home,
            &["build", "-q", "-t", "one", "--cache-to", &to, context],
        );
        let progress = daemon.build(&format!("--import-cache {}", inside("ours")));
        assert_eq!(ran(&progress), Vec::<&str>::new(), "{url}: {progress}");
        assert!(progress.contains("CACHED"), "{url}: {progress}");

        // BuildKit writes, Elfo has its result.
        daemon.build(&format!(
            "--export-cache {},mode=max --output type=local,dest=/result-{url}",
            inside("theirs")
        ));
        let made = out.join("final");
        let o = docker(&[
            "cp",
            &format!("{}:/result-{url}/final", daemon.0),
            &made.to_string_lossy(),
        ]);
        assert!(o.status.success(), "{}", describe(&o));
        let home2 = folder(&format!("home-gha-2-{url}"));
        let from = spec("127.0.0.1", "theirs");
        let o = elfo(
            &home2,
            &["build", "-t", "two", "--cache-from", &from, context],
        );
        let got = elfo(&home2, &["run", "--rm", "two", "cat", "/final"]);
        assert_eq!(
            String::from_utf8_lossy(&got.stdout),
            std::fs::read_to_string(&made).expect("read"),
            "{url}: {}",
            describe(&o)
        );
        for p in [out, home, home2] {
            let _ = std::fs::remove_dir_all(p);
        }
    }
    let keys = store.lock().unwrap().keys();
    assert!(
        keys.iter().any(|k| k.starts_with("index-url_v2-ours-1-")),
        "{keys:?}"
    );
    let _ = std::fs::remove_dir_all(ctx);
}

/// Git in a console nobody sees, with an identity of its own.
fn git(dir: &Path, args: &[&str]) -> Output {
    let o = Command::new("git")
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .output_in_time()
        .expect("run git");
    assert!(o.status.success(), "{}", describe(&o));
    o
}

/// A web server of `dir`: its file `f.txt`, and its repository `repo.git` over smart HTTP.
fn web(dir: PathBuf) -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let dir = dir.clone();
            std::thread::spawn(move || serve(&dir, stream));
        }
    });
    port
}

fn serve(dir: &Path, stream: TcpStream) -> Option<()> {
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let (method, target) = (words.next()?.to_string(), words.next()?.to_string());
    let mut length = 0;
    loop {
        line.clear();
        reader.read_line(&mut line).ok()?;
        let Some((name, value)) = line.trim().split_once(':') else {
            break;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let repository = dir.join("repo.git");
    let upload = |more: &[&str], input: &[u8]| {
        let mut child = Command::new("git")
            .creation_flags(0x0800_0000)
            .args(["upload-pack", "--stateless-rpc"])
            .args(more)
            .arg(&repository)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn_in_time()
            .ok()?;
        child.stdin.take()?.write_all(input).ok()?;
        Some(child.wait_with_output().ok()?.stdout)
    };
    let (kind, answer) = if target == "/f.txt" {
        ("text/plain", std::fs::read(dir.join("f.txt")).ok()?)
    } else if target.starts_with("/repo.git/info/refs") {
        let mut all = b"001e# service=git-upload-pack\n0000".to_vec();
        all.extend(upload(&["--advertise-refs"], &[])?);
        ("application/x-git-upload-pack-advertisement", all)
    } else if method == "POST" && target == "/repo.git/git-upload-pack" {
        ("application/x-git-upload-pack-result", upload(&[], &body)?)
    } else {
        ("text/plain", Vec::new())
    };
    let status = if answer.is_empty() {
        "404 Not Found"
    } else {
        "200 OK"
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Last-Modified: Tue, 15 Dec 2026 10:00:00 GMT\r\nConnection: close\r\n\r\n",
        answer.len()
    );
    let stream = reader.get_mut();
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(&answer).ok()
}

#[test]
fn http_and_git_sources_have_the_keys_of_buildkit() {
    let Some(daemon) = Daemon::start() else {
        return;
    };
    let site = folder("web");
    std::fs::write(site.join("f.txt"), "from the web\n").expect("write");
    let work = site.join("work");
    std::fs::create_dir_all(work.join("sub")).expect("create");
    std::fs::write(work.join("r.txt"), "first\n").expect("write");
    std::fs::write(work.join("sub/s.txt"), "below\n").expect("write");
    // The modes are those git records, whatever the files look like.
    std::fs::write(work.join("sub/run.txt"), "set\n").expect("write");
    std::fs::write(work.join("sub/plain.sh"), "#!/bin/sh\n").expect("write");
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["add", "."]);
    git(&work, &["update-index", "--chmod=+x", "sub/run.txt"]);
    git(&work, &["commit", "-q", "-m", "one"]);
    git(&work, &["tag", "-a", "-m", "v1", "v1"]);
    git(&site, &["clone", "-q", "--bare", "work", "repo.git"]);
    let port = web(site.clone());

    let ctx = folder("ctx-sources");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM alpine:3.20 AS get\nARG SRC\nADD ${SRC}/f.txt /w/\nADD ${SRC}/repo.git#main /w/main/\n\
         ADD ${SRC}/repo.git#v1:sub /w/tag/\nADD --keep-git-dir=true ${SRC}/repo.git /w/kept/\n\
         FROM alpine:3.20\nCOPY --from=get /w /w\nRUN cat /w/f.txt /w/main/r.txt /w/tag/s.txt /w/kept/r.txt > /final && head -c 16 /dev/urandom | od -x >> /final\n",
    )
    .expect("write");
    daemon.take_context(&ctx);
    let context = ctx.to_str().expect("utf8");
    let ours = format!("SRC=http://127.0.0.1:{port}");
    let theirs = format!("--opt build-arg:SRC=http://host.docker.internal:{port}");

    // Elfo writes, BuildKit runs no step.
    let out = folder("cache-sources");
    let to = format!("type=local,dest={},mode=max", out.join("elfo").display());
    let home = folder("home-sources-1");
    elfo(
        &home,
        &[
            "build",
            "-q",
            "-t",
            "one",
            "--build-arg",
            &ours,
            "--cache-to",
            &to,
            context,
        ],
    );
    daemon.copy_in(&out.join("elfo"), "/from-elfo");
    let progress = daemon.build(&format!(
        "{theirs} --import-cache type=local,src=/from-elfo"
    ));
    assert!(progress.contains("CACHED"), "{progress}");
    assert_eq!(ran(&progress), Vec::<&str>::new(), "{progress}");

    // BuildKit writes, Elfo has its result.
    daemon.build(&format!(
        "{theirs} --export-cache type=local,dest=/from-bk,mode=max --output type=local,dest=/result"
    ));
    for (from, to) in [
        ("/from-bk", out.join("buildkit")),
        ("/result/final", out.join("final")),
    ] {
        let o = docker(&["cp", &format!("{}:{from}", daemon.0), &to.to_string_lossy()]);
        assert!(o.status.success(), "{}", describe(&o));
    }
    let from = format!("type=local,src={}", out.join("buildkit").display());
    let home2 = folder("home-sources-2");
    let o = elfo(
        &home2,
        &[
            "build",
            "-t",
            "two",
            "--build-arg",
            &ours,
            "--cache-from",
            &from,
            context,
        ],
    );
    let said = String::from_utf8_lossy(&o.stderr).into_owned();
    let got = elfo(&home2, &["run", "--rm", "two", "cat", "/final"]);
    assert_eq!(
        String::from_utf8_lossy(&got.stdout),
        std::fs::read_to_string(out.join("final")).expect("read"),
        "{said}"
    );
    for p in [site, ctx, out, home, home2] {
        let _ = std::fs::remove_dir_all(p);
    }
}
