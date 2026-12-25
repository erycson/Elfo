//! login, push, pull and search against a small registry that runs in the test.

mod common;
use common::{InTime, describe, fixture};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Store {
    blobs: HashMap<String, Vec<u8>>,
    manifests: HashMap<String, (String, Vec<u8>)>,
    uploads: u32,
    log: Vec<String>,
}

fn reply(s: &mut TcpStream, status: &str, headers: &[(&str, String)], body: &[u8], head: bool) {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let _ = s.write_all(out.as_bytes());
    if !head {
        let _ = s.write_all(body);
    }
}

fn serve(mut s: TcpStream, st: Arc<Mutex<Store>>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 65536];
    let end = loop {
        let n = s.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).to_string();
    let mut lines = head.lines();
    let first = lines.next().unwrap_or("").to_string();
    let (method, target) = {
        let mut it = first.split(' ');
        (
            it.next().unwrap_or("").to_string(),
            it.next().unwrap_or("").to_string(),
        )
    };
    let header = |name: &str| {
        head.lines().find_map(|l| {
            l.split_once(':')
                .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.trim().to_string())
        })
    };
    let len: usize = header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < end + len {
        let n = s.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = buf[end..].to_vec();
    let is_head = method == "HEAD";
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    st.lock().unwrap().log.push(format!("{method} {path}"));

    if path.starts_with("/v2/search/") {
        let j = format!(
            "{{\"results\":[{{\"repo_name\":\"library/{}\",\"short_description\":\"a very official thing\",\"star_count\":42,\"is_official\":true}},{{\"repo_name\":\"someone/{}\",\"short_description\":\"\",\"star_count\":1,\"is_official\":false}}]}}",
            query
                .trim_start_matches("query=")
                .split('&')
                .next()
                .unwrap_or(""),
            query
                .trim_start_matches("query=")
                .split('&')
                .next()
                .unwrap_or("")
        );
        return reply(
            &mut s,
            "200 OK",
            &[("Content-Type", "application/json".into())],
            j.as_bytes(),
            false,
        );
    }
    // Basic authentication: user "ana", password "pw".
    if header("authorization").as_deref() != Some("Basic YW5hOnB3") {
        return reply(
            &mut s,
            "401 Unauthorized",
            &[("WWW-Authenticate", "Basic realm=\"mock\"".into())],
            b"",
            is_head,
        );
    }
    let mut g = st.lock().unwrap();
    let rest = path.trim_start_matches("/v2/");
    if rest.is_empty() {
        return reply(&mut s, "200 OK", &[], b"{}", false);
    }
    if let Some((repo, tail)) = rest.split_once("/blobs/uploads/") {
        if method == "POST" {
            g.uploads += 1;
            let loc = format!("/v2/{repo}/blobs/uploads/u{}", g.uploads);
            return reply(&mut s, "202 Accepted", &[("Location", loc)], b"", false);
        }
        let digest = query
            .split('&')
            .find_map(|q| q.strip_prefix("digest="))
            .unwrap_or("")
            .to_string();
        let _ = tail;
        g.blobs.insert(digest, body);
        return reply(&mut s, "201 Created", &[], b"", false);
    }
    if let Some((_, d)) = rest.split_once("/blobs/") {
        return match g.blobs.get(d) {
            Some(b) => {
                let b = b.clone();
                reply(
                    &mut s,
                    "200 OK",
                    &[("Content-Type", "application/octet-stream".into())],
                    &b,
                    is_head,
                )
            }
            None => reply(&mut s, "404 Not Found", &[], b"", is_head),
        };
    }
    if let Some((repo, tag)) = rest.split_once("/manifests/") {
        let key = format!("{repo}:{tag}");
        if method == "PUT" {
            let kind = header("content-type").unwrap_or_default();
            g.manifests.insert(key, (kind, body));
            return reply(&mut s, "201 Created", &[], b"", false);
        }
        return match g.manifests.get(&key) {
            Some((k, b)) => {
                let (k, b) = (k.clone(), b.clone());
                reply(&mut s, "200 OK", &[("Content-Type", k)], &b, is_head)
            }
            None => reply(&mut s, "404 Not Found", &[], b"", is_head),
        };
    }
    reply(&mut s, "404 Not Found", &[], b"", is_head)
}

fn registry() -> (String, Arc<Mutex<Store>>) {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = format!("127.0.0.1:{}", l.local_addr().expect("addr").port());
    let st = Arc::new(Mutex::new(Store::default()));
    let shared = st.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let st = shared.clone();
            std::thread::spawn(move || serve(c, st));
        }
    });
    (addr, st)
}

fn folder(name: &str) -> PathBuf {
    let p = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create the folder");
    p
}

fn elfo(home: &Path, hub: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .env("ELFO_HUB", hub)
        // The cache format of Elfo: no frontend is pulled from the mock.
        .env("ELFO_CACHE_FRONTEND", "off")
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader")
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

#[test]
fn login_push_pull_and_search() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (addr, st) = registry();
    let hub = format!("http://{addr}");
    let (home, ctx) = (folder("home-reg"), folder("ctx-reg"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nLABEL k=v\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let name = format!("{addr}/team/bb:1");
    let run = |args: &[&str]| elfo(&home, &hub, args);
    assert!(
        run(&["build", "-t", &name, ctx.to_str().expect("utf8")])
            .status
            .success()
    );

    // Without login the registry refuses; with the wrong password too.
    let o = run(&["push", &name]);
    assert!(!o.status.success(), "{}", describe(&o));
    let o = run(&["login", "-u", "ana", "-p", "wrong", &addr]);
    assert!(!o.status.success(), "{}", describe(&o));
    let o = run(&["login", "-u", "ana", "-p", "pw", &addr]);
    assert!(out(&o).contains("Login Succeeded"), "{}", describe(&o));

    let o = run(&["push", &name]);
    assert!(o.status.success(), "{}", describe(&o));
    assert!(out(&o).contains("1: digest: sha256:"), "{}", describe(&o));
    assert!(st.lock().unwrap().manifests.contains_key("team/bb:1"));
    // A second push finds the blobs already there and sends none.
    let before = st
        .lock()
        .unwrap()
        .log
        .iter()
        .filter(|l| l.starts_with("POST"))
        .count();
    assert!(run(&["push", &name]).status.success());
    let after = st
        .lock()
        .unwrap()
        .log
        .iter()
        .filter(|l| l.starts_with("POST"))
        .count();
    assert_eq!(before, after);

    // Remove locally and pull it back: digests are checked by pull.
    assert!(run(&["rmi", &name]).status.success());
    let o = run(&["pull", &name]);
    assert!(o.status.success(), "{}", describe(&o));
    // Docker's pull output: the digest line, the status and the full reference.
    let t = out(&o);
    assert!(t.contains("Pulling from"), "{t}");
    assert!(t.contains("Digest: sha256:"), "{t}");
    assert!(t.contains("Status: Downloaded newer image for"), "{t}");
    let o = run(&["image", "inspect", "-f", "{{.RepoDigests}}", &name]);
    assert!(out(&o).contains("@sha256:"), "{}", describe(&o));
    let o = run(&["pull", &name]);
    assert!(
        out(&o).contains("Image is up to date for"),
        "{}",
        describe(&o)
    );
    let o = run(&["run", "--rm", &name, "echo", "from the registry"]);
    assert_eq!(out(&o).trim(), "from the registry", "{}", describe(&o));
    // The forms with a Compose file download a missing image too.
    let file = ctx.join("compose.yml");
    let file = file.to_str().expect("utf8");
    let compose = |policy: &str| {
        let text = format!("services:\n  app:\n    image: {name}\n{policy}");
        std::fs::write(file, text).expect("write");
    };
    for args in [
        vec!["run", "-f", file, "echo", "from the file"],
        vec!["run", &name, "-f", file, "echo", "from the file"],
    ] {
        compose("");
        assert!(run(&["rmi", "-f", &name]).status.success());
        let o = run(&args);
        assert_eq!(out(&o).trim(), "from the file", "{}", describe(&o));
    }
    // `pull_policy: never` keeps the store as it is.
    compose("    pull_policy: never\n");
    assert!(run(&["rmi", "-f", &name]).status.success());
    let o = run(&["run", "-f", file, "echo", "no"]);
    assert!(!o.status.success(), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("No such image"),
        "{}",
        describe(&o)
    );
    assert!(run(&["pull", &name]).status.success());
    let o = run(&["image", "inspect", "-f", "{{json .Config.Labels}}", &name]);
    assert_eq!(out(&o).trim(), "{\"k\":\"v\"}");

    // Logout forgets the password.
    assert!(out(&run(&["logout", &addr])).contains("Removing login credentials"));
    assert!(!run(&["push", &name]).status.success());

    // search
    let o = run(&["search", "--limit", "5", "nginx"]);
    let t = out(&o);
    assert!(
        t.starts_with("NAME") && t.contains("library/nginx") && t.contains("[OK]"),
        "{}",
        describe(&o)
    );
    let o = run(&[
        "search",
        "-f",
        "is-official=true",
        "--format",
        "{{.Name}}",
        "nginx",
    ]);
    assert_eq!(out(&o).trim(), "library/nginx");
}

#[test]
fn the_build_cache_travels_by_registry_folder_and_image() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (addr, st) = registry();
    let hub = format!("http://{addr}");
    let (home, ctx) = (folder("home-cache"), folder("ctx-cache"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nRUN [\"/bin/busybox\",\"sh\",\"-c\",\"echo 1 > /one\"]\n",
    )
    .expect("write");
    let run = |args: &[&str]| elfo(&home, &hub, args);
    let o = run(&["login", "-u", "ana", "-p", "pw", &addr]);
    assert!(o.status.success(), "{}", describe(&o));
    let context = ctx.to_str().expect("utf8");
    let cache = ctx.join("cache");
    let dest = format!("type=local,dest={}", cache.display());
    let src = format!("type=local,src={}", cache.display());
    let by_registry = format!("type=registry,ref={addr}/team/cache:1");
    let image = format!("{addr}/team/inline:1");
    for (to, from) in [
        (by_registry.as_str(), by_registry.as_str()),
        (&dest, &src),
        ("type=inline", &image),
    ] {
        assert!(run(&["builder", "prune", "-f"]).status.success());
        let o = run(&["build", "-t", &image, "--cache-to", to, context]);
        assert!(o.status.success(), "{}", describe(&o));
        if to == "type=inline" {
            let o = run(&["push", &image]);
            assert!(o.status.success(), "{}", describe(&o));
        }
        assert!(run(&["builder", "prune", "-f"]).status.success());
        let o = run(&["build", "-t", "again", "--cache-from", from, context]);
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("CACHED RUN"),
            "{to}: {}",
            describe(&o)
        );
    }
    assert!(st.lock().unwrap().manifests.contains_key("team/cache:1"));
    assert!(cache.join("index.json").is_file());
}

#[test]
fn a_pushed_image_carries_its_attestations() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (addr, st) = registry();
    let hub = format!("http://{addr}");
    let (home, ctx) = (folder("home-att"), folder("ctx-att"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    // A scanner of BuildKit's protocol: it lists what it was given.
    std::fs::write(
        ctx.join("Scanner"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\",\"sh\",\"-c\",\
         \"printf '{\\\"predicate\\\":{\\\"name\\\":\\\"%s\\\"}}' $(/bin/busybox ls $BUILDKIT_SCAN_SOURCE/bin) \
         > $BUILDKIT_SCAN_DESTINATION/core.spdx.json\"]\n",
    )
    .expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\n",
    )
    .expect("write");
    let run = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .current_dir(&ctx)
            .env("ELFO_HOME", &home)
            .env("ELFO_HUB", &hub)
            .output_in_time()
            .expect("run the loader");
        assert!(o.status.success(), "{}", describe(&o));
        o
    };
    run(&["login", "-u", "ana", "-p", "pw", &addr]);
    run(&["build", "-t", "scanner", "-f", "Scanner", "."]);
    let name = format!("{addr}/team/att:1");
    run(&[
        "build",
        "-t",
        &name,
        "--sbom",
        "generator=scanner",
        "--push",
        ".",
    ]);
    {
        let store = st.lock().unwrap();
        let index = String::from_utf8_lossy(&store.manifests["team/att:1"].1).to_string();
        assert!(index.contains("attestation-manifest"), "{index}");
        let all: Vec<String> = store
            .blobs
            .values()
            .map(|b| String::from_utf8_lossy(b).to_string())
            .collect();
        assert!(all.iter().any(|b| b.contains("\"name\":\"busybox\"")));
        assert!(
            all.iter()
                .any(|b| b.contains("https://slsa.dev/provenance/v1"))
        );
    }
    // The image itself is as any other, after a save and a load too.
    run(&["save", "-o", "att.tar", &name]);
    run(&["rmi", &name]);
    run(&["load", "-i", "att.tar"]);
    run(&["run", "--rm", &name, "/bin/busybox", "true"]);
    run(&[
        "build",
        "-o",
        "type=local,dest=out",
        "--provenance",
        "mode=max",
        ".",
    ]);
    let provenance = std::fs::read_to_string(ctx.join("out/provenance.json")).expect("read");
    assert!(provenance.contains("COPY busybox"), "{provenance}");
}
