//! The Docker Engine API of `elfo api`, spoken over HTTP as a Docker client does.

use std::os::windows::process::CommandExt;

/// Children that must never put a console window on the screen.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
mod common;
use common::{InTime, describe, fixture};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn folder(name: &str) -> PathBuf {
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create the folder");
    p
}

/// An image `bb` with busybox; `false` when the fixture was not downloaded.
fn image(home: &Path, ctx: &Path) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let built = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["build", "-t", "bb", ctx.to_str().expect("utf8")])
        .env("ELFO_HOME", home)
        .output_in_time()
        .expect("build");
    assert!(built.status.success(), "{}", describe(&built));
    true
}

struct Server {
    child: Child,
    address: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(home: &Path) -> Server {
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("a free port")
            .port();
        let address = format!("127.0.0.1:{port}");
        let child = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(["api", "-H", &format!("tcp://{address}")])
            .env("ELFO_HOME", home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn_in_time()
            .expect("start the server");
        let server = Server { child, address };
        let begin = Instant::now();
        while TcpStream::connect(&server.address).is_err() {
            assert!(begin.elapsed() < Duration::from_secs(20), "no server");
            std::thread::sleep(Duration::from_millis(50));
        }
        server
    }

    fn send(&self, head: &str, body: &[u8]) -> TcpStream {
        let mut s = TcpStream::connect(&self.address).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(60)))
            .expect("timeout");
        let head = format!(
            "{head} HTTP/1.1\r\nHost: elfo\r\nContent-Length: {}\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).expect("send");
        s
    }

    /// Status and body of one request.
    fn call(&self, method: &str, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut s = self.send(&format!("{method} /v1.47{path}"), body);
        s.write_all(b"Connection: close\r\n\r\n").expect("send");
        s.write_all(body).expect("send");
        let mut all = Vec::new();
        s.read_to_end(&mut all).expect("answer");
        let end = find(&all, b"\r\n\r\n").expect("headers");
        let head = String::from_utf8_lossy(&all[..end]).to_lowercase();
        let status = head
            .split_whitespace()
            .nth(1)
            .and_then(|n| n.parse().ok())
            .expect("status");
        let mut body = all[end + 4..].to_vec();
        if head.contains("transfer-encoding: chunked") {
            body = dechunk(&body);
        }
        (status, body)
    }

    fn json(&self, method: &str, path: &str, body: &str) -> (u16, serde_json::Value) {
        let (status, body) = self.call(method, path, body.as_bytes());
        let v = serde_json::from_slice(&body).unwrap_or_default();
        (status, v)
    }

    /// A hijacked request: sends `input`, then ends it, and returns what the other side sent.
    fn hijack(&self, path: &str, body: &str, input: &[u8]) -> Vec<u8> {
        finish(self.take_over(path, body), input)
    }

    /// The connection once the server says it took it over.
    fn take_over(&self, path: &str, body: &str) -> TcpStream {
        let mut s = self.send(&format!("POST /v1.47{path}"), body.as_bytes());
        s.write_all(b"Connection: Upgrade\r\nUpgrade: tcp\r\n\r\n")
            .expect("send");
        s.write_all(body.as_bytes()).expect("send");
        let mut seen = Vec::new();
        let mut byte = [0u8; 1];
        while !seen.ends_with(b"\r\n\r\n") {
            assert_eq!(s.read(&mut byte).expect("headers"), 1);
            seen.push(byte[0]);
        }
        assert!(
            seen.starts_with(b"HTTP/1.1 101"),
            "{}",
            String::from_utf8_lossy(&seen)
        );
        s
    }
}

/// Killed from outside, a container ends with 137 for the API too, and not because of its memory.
#[test]
fn a_loader_killed_from_outside_is_told_as_137() {
    let (home, ctx) = (folder("home-apikilled"), folder("ctx-apikilled"));
    if !image(&home, &ctx) {
        return;
    }
    let server = Server::start(&home);
    let create = r#"{"Image":"bb","Entrypoint":["/bin/busybox"],"Cmd":["sleep","120"]}"#;
    let (status, _) = server.json("POST", "/containers/create?name=elfoapi-k", create);
    assert_eq!(status, 201);
    let (status, _) = server.json("POST", "/containers/elfoapi-k/start", "");
    assert_eq!(status, 204);
    let (code, state) = std::thread::scope(|s| {
        let waited = s.spawn(|| server.json("POST", "/containers/elfoapi-k/wait", "").1);
        let (_, v) = server.json("GET", "/containers/elfoapi-k/json", "");
        let pid = v["State"]["Pid"].to_string();
        let killed = Command::new("taskkill")
            .args(["/F", "/PID", &pid])
            .stdin(Stdio::null())
            .output_in_time()
            .expect("taskkill");
        assert!(killed.status.success(), "{}", describe(&killed));
        let code = waited.join().expect("wait");
        let (_, v) = server.json("GET", "/containers/elfoapi-k/json", "");
        (code, v["State"].clone())
    });
    assert_eq!(code["StatusCode"], 137);
    assert_eq!(state["Status"], "exited", "{state}");
    assert_eq!(state["ExitCode"], 137, "{state}");
    assert_eq!(state["OOMKilled"], false, "{state}");
    let (_, all) = server.json("GET", "/containers/json?all=1", "");
    let told = all[0]["Status"].as_str().unwrap_or_default();
    assert!(told.starts_with("Exited (137)"), "{all}");
    let (status, _) = server.json("DELETE", "/containers/elfoapi-k", "");
    assert_eq!(status, 204);
}

/// Sends `input`, ends it and reads what comes until the server closes.
fn finish(mut s: TcpStream, input: &[u8]) -> Vec<u8> {
    send_input(&mut s, input);
    let mut out = Vec::new();
    s.read_to_end(&mut out).expect("output");
    out
}

fn send_input(s: &mut TcpStream, input: &[u8]) {
    s.write_all(input).expect("input");
    s.shutdown(std::net::Shutdown::Write).expect("end of input");
}

fn find(data: &[u8], what: &[u8]) -> Option<usize> {
    data.windows(what.len()).position(|w| w == what)
}

fn dechunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(end) = find(data, b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&data[..end]).trim(), 16)
            .expect("chunk size");
        if size == 0 {
            break;
        }
        out.extend_from_slice(&data[end + 2..end + 2 + size]);
        data = &data[end + 2 + size + 2..];
    }
    out
}

/// The `(stream, data)` frames of a container without a terminal, joined per stream.
fn frames(mut data: &[u8]) -> (String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    while data.len() >= 8 {
        let n = u32::from_be_bytes(data[4..8].try_into().expect("size")) as usize;
        let piece = &data[8..8 + n];
        match data[0] {
            2 => err.extend_from_slice(piece),
            _ => out.extend_from_slice(piece),
        }
        data = &data[8 + n..];
    }
    (
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

/// A hook that fails is the error of `start`, and the container stays created.
#[test]
fn a_failing_cdi_hook_fails_the_start_over_the_api() {
    let (home, ctx) = (folder("home-api-hook"), folder("ctx-api-hook"));
    if !image(&home, &ctx) {
        return;
    }
    let specs = home.join("etc").join("cdi");
    std::fs::create_dir_all(&specs).expect("specs");
    let spec = serde_json::json!({
        "cdiVersion": "0.6.0",
        "kind": "elfo.test/dev",
        "devices": [{"name": "fail", "containerEdits": {"hooks": [{
            "hookName": "startContainer",
            "path": "/bin/busybox",
            "args": ["busybox", "sh", "-c", "echo boom >&2; exit 7"],
        }]}}],
    });
    std::fs::write(specs.join("fail.json"), spec.to_string()).expect("spec");
    let api = Server::start(&home);
    let body = serde_json::json!({
        "Image": "bb",
        "Cmd": ["true"],
        "HostConfig": {"DeviceRequests": [{"Driver": "cdi", "DeviceIDs": ["elfo.test/dev=fail"]}]},
    });
    let (status, v) = api.json("POST", "/containers/create?name=h", &body.to_string());
    assert_eq!(status, 201, "{v}");
    let (status, v) = api.json("POST", "/containers/h/start", "");
    assert_eq!(status, 500, "{v}");
    let message = v["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("error running startContainer hook #0: exit status 7")
            && message.contains("boom"),
        "{v}"
    );
    let (_, v) = api.json("GET", "/containers/h/json", "");
    assert_eq!(v["State"]["Status"], "created", "{v}");
    assert_eq!(v["State"]["ExitCode"], 128, "{v}");
    assert_eq!(v["State"]["Running"], false, "{v}");
}

#[test]
fn containers_over_the_api() {
    let (home, ctx) = (folder("home-api1"), folder("ctx-api1"));
    if !image(&home, &ctx) {
        return;
    }
    let api = Server::start(&home);
    assert_eq!(api.call("GET", "/_ping", b""), (200, b"OK".to_vec()));
    let (_, v) = api.json("GET", "/version", "");
    assert_eq!(v["ApiVersion"], "1.47");
    let (status, v) = api.json("POST", "/containers/create", r#"{"Image":"nothing"}"#);
    assert_eq!(status, 404, "{v}");

    // Values arrive as they are: `$` is not interpolated and arguments keep their spaces.
    let (status, v) = api.json(
        "POST",
        "/containers/create?name=a",
        r#"{"Image":"bb","Cmd":["sh","-c","echo \"$A\"; echo bad >&2; exit 3"],
           "Env":["A=x$y  z"],"Labels":{"team":"a"}}"#,
    );
    assert_eq!(status, 201, "{v}");
    assert_eq!(api.call("POST", "/containers/a/start", b"").0, 204);
    let (_, v) = api.json("POST", "/containers/a/wait", "");
    assert_eq!(v["StatusCode"], 3, "{v}");
    let (status, body) = api.call("GET", "/containers/a/logs?stdout=1&stderr=1", b"");
    assert_eq!(status, 200);
    let (out, err) = frames(&body);
    assert!(
        out.contains("x$y  z\n") && (out + &err).contains("bad"),
        "logs"
    );
    let (_, v) = api.json("GET", "/containers/a/json", "");
    assert_eq!(v["Config"]["Env"][0], "A=x$y  z", "{v}");
    assert_eq!(v["State"]["ExitCode"], 3, "{v}");
    let (_, v) = api.json(
        "GET",
        "/containers/json?all=1&filters=%7B%22label%22%3A%5B%22team%3Da%22%5D%7D",
        "",
    );
    assert_eq!(v[0]["Names"][0], "/a", "{v}");
    assert_eq!(v.as_array().map(Vec::len), Some(1), "{v}");
    assert_eq!(api.call("DELETE", "/containers/a", b"").0, 204);
    assert_eq!(api.json("GET", "/containers/a/json", "").0, 404);

    // Attach before start: the input reaches the program and `--rm` loses no output.
    let (status, v) = api.json(
        "POST",
        "/containers/create?name=b",
        r#"{"Image":"bb","Cmd":["cat"],"OpenStdin":true,"StdinOnce":true,"HostConfig":{"AutoRemove":true}}"#,
    );
    assert_eq!(status, 201, "{v}");
    let attached = api.take_over(
        "/containers/b/attach?stream=1&stdin=1&stdout=1&stderr=1",
        "",
    );
    assert_eq!(api.call("POST", "/containers/b/start", b"").0, 204);
    let (out, _) = frames(&finish(attached, b"through the pipe\n"));
    assert_eq!(out, "through the pipe\n");

    // The size of a terminal follows `resize`.
    let (status, v) = api.json(
        "POST",
        "/containers/create?name=t",
        r#"{"Image":"bb","Tty":true,"Cmd":["sh","-c","i=0; until [ \"$(/bin/busybox stty size)\" = \"41 123\" ] || [ $i = 600 ]; do /bin/busybox sleep 0.1; i=$((i+1)); done; /bin/busybox stty size"]}"#,
    );
    assert_eq!(status, 201, "{v}");
    assert_eq!(api.call("POST", "/containers/t/start", b"").0, 204);
    assert_eq!(
        api.call("POST", "/containers/t/resize?h=41&w=123", b"").0,
        200
    );
    api.json("POST", "/containers/t/wait", "");
    let (_, body) = api.call("GET", "/containers/t/logs?stdout=1", b"");
    let out = String::from_utf8_lossy(&body);
    assert!(out.contains("41 123"), "{out}");
    assert_eq!(api.call("DELETE", "/containers/t", b"").0, 204);

    // Exec and files of a running container.
    let (status, v) = api.json(
        "POST",
        "/containers/create?name=c",
        r#"{"Image":"bb","Cmd":["sleep","60"]}"#,
    );
    assert_eq!(status, 201, "{v}");
    assert_eq!(api.call("POST", "/containers/c/start", b"").0, 204);
    assert_eq!(api.call("POST", "/containers/c/start", b"").0, 304);
    // A running container takes a new name, and its old one is free for another.
    assert_eq!(api.call("POST", "/containers/c/rename?name=d", b"").0, 204);
    let (_, v) = api.json("GET", "/containers/d/json", "");
    assert_eq!(v["State"]["Running"], true, "{v}");
    // Not by `inspect`: "c" may also be the start of another container's ID.
    let (_, v) = api.json("GET", "/containers/json?all=1", "");
    assert!(!v.to_string().contains("\"/c\""), "{v}");
    let (status, v) = api.json("POST", "/containers/create?name=c", r#"{"Image":"bb"}"#);
    assert_eq!(status, 201, "{v}");
    // Its folder is taken by the renamed one, but it is still called `c`.
    let (_, v) = api.json("GET", "/containers/json?all=1", "");
    assert!(v.to_string().contains("\"/c\""), "{v}");
    assert!(!v.to_string().contains("c~1"), "{v}");
    // A prune that asks for a label nothing has removes nothing.
    let (status, v) = api.json(
        "POST",
        "/containers/prune?filters=%7B%22label%22%3A%5B%22nothing%3Dhas%22%5D%7D",
        "",
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["ContainersDeleted"], serde_json::json!([]), "{v}");
    assert_eq!(api.call("DELETE", "/containers/c", b"").0, 204);
    assert_eq!(api.call("POST", "/containers/d/rename?name=c", b"").0, 204);
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(5);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "note", &b"sent\n"[..])
        .expect("tar");
    let tar = tar.into_inner().expect("tar");
    let (status, body) = api.call("PUT", "/containers/c/archive?path=/", &tar);
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let (_, v) = api.json(
        "POST",
        "/containers/c/exec",
        r#"{"Cmd":["busybox","sh","-c","/bin/busybox cat /note; exit 7"],"AttachStdout":true,"AttachStderr":true}"#,
    );
    let id = v["Id"].as_str().expect("exec id").to_string();
    let out = api.hijack(&format!("/exec/{id}/start"), "{}", b"");
    assert_eq!(frames(&out).0, "sent\n", "{out:?} {:?}", frames(&out).1);
    let (_, v) = api.json("GET", &format!("/exec/{id}/json"), "");
    assert_eq!(v["ExitCode"], 7, "{v}");
    let (status, body) = api.call("GET", "/containers/c/archive?path=/note", b"");
    assert_eq!(status, 200);
    assert!(find(&body, b"sent\n").is_some());
    let both =
        r#"{"Image":"bb","HostConfig":{"AutoRemove":true,"RestartPolicy":{"Name":"always"}}}"#;
    let (status, v) = api.json("POST", "/containers/create?name=both", both);
    assert_eq!(status, 400, "{v}");
    let said = "can't create 'AutoRemove' container with restart policy";
    assert_eq!(v["message"], said);
    // What a paused container answers, and what it refuses.
    assert_eq!(api.call("POST", "/containers/c/pause", b"").0, 204);
    let (status, v) = api.json("GET", "/containers/c/top?ps_args=-o%20pid,args", "");
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["Titles"], serde_json::json!(["PID", "COMMAND"]), "{v}");
    assert_eq!(v["Processes"][0][0], "1", "{v}");
    let command = v["Processes"][0][1].as_str().unwrap_or("");
    assert!(command.ends_with("sleep 60"), "{v}");
    let (status, v) = api.json("GET", "/containers/c/top", "");
    assert_eq!(
        (status, v["Titles"].as_array().map(Vec::len)),
        (200, Some(8))
    );
    let (status, v) = api.json("POST", "/containers/c/attach?stream=1&stdout=1", "");
    assert_eq!(status, 409, "{v}");
    assert_eq!(
        v["message"],
        "container c is paused, unpause the container before attach"
    );
    let (status, v) = api.json("POST", "/containers/c/start", "");
    assert_eq!(status, 409, "{v}");
    assert_eq!(
        v["message"],
        "cannot start a paused container, try unpause instead"
    );
    // One of 0.2.4, which says nothing of the shape of its memory.
    let stats = "/containers/c/stats?stream=false&one-shot=true";
    let (_, v) = api.json("GET", stats, "");
    assert!(v["pids_stats"]["current"].as_u64() > Some(0), "{v}");
    let records = std::fs::read_dir(home.join("run")).expect("records");
    for at in records.filter_map(|e| Some(e.ok()?.path())) {
        let text = std::fs::read_to_string(&at).unwrap_or_default();
        if text.lines().any(|l| l == "name=c") {
            let kept = text.lines().filter(|l| !l.starts_with("tree="));
            std::fs::write(&at, kept.map(|l| format!("{l}\n")).collect::<String>())
                .expect("write the record");
        }
    }
    let (_, v) = api.json("GET", stats, "");
    assert_eq!(v["pids_stats"], serde_json::json!({}), "{v}");
    let (status, v) = api.json("GET", "/containers/c/top", "");
    assert_eq!(status, 500, "{v}");
    let message = v["message"].as_str().unwrap_or("");
    assert!(message.contains("another version of Elfo"), "{v}");
    let (status, _) = api.call("POST", "/containers/c/kill", b"");
    assert_eq!(status, 204);
    let (_, v) = api.json("POST", "/containers/c/wait", "");
    assert_eq!(v["StatusCode"], 137, "{v}");
    assert_eq!(api.call("DELETE", "/containers/c", b"").0, 204);

    // Volumes, networks and images.
    let (status, v) = api.json("POST", "/volumes/create", r#"{"Name":"data"}"#);
    assert_eq!(status, 201, "{v}");
    let (_, v) = api.json("GET", "/volumes", "");
    assert_eq!(v["Volumes"][0]["Name"], "data", "{v}");
    assert_eq!(api.call("DELETE", "/volumes/data", b"").0, 204);
    let (status, v) = api.json("POST", "/networks/create", r#"{"Name":"net"}"#);
    assert_eq!(status, 201, "{v}");
    let (_, v) = api.json("GET", "/networks/net", "");
    assert_eq!(v["Name"], "net", "{v}");
    assert_eq!(api.call("DELETE", "/networks/net", b"").0, 204);
    let (_, v) = api.json("GET", "/images/json", "");
    assert_eq!(v[0]["RepoTags"][0], "bb:latest", "{v}");

    // A container that asked for the socket reaches the API from inside.
    let request = "printf 'GET /_ping HTTP/1.1\\r\\nHost: d\\r\\nConnection: close\\r\\n\\r\\n' \
        | /bin/busybox nc local:/var/run/docker.sock";
    for option in [
        &["--use-api-socket"][..],
        &["-v", "/var/run/docker.sock:/var/run/docker.sock"],
    ] {
        let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(["run", "--rm"])
            .args(option)
            .args(["bb", "sh", "-c", request])
            .env("ELFO_HOME", &home)
            .output_in_time()
            .expect("run");
        assert!(
            find(&o.stdout, b"200 OK").is_some(),
            "{option:?}: {}",
            describe(&o)
        );
    }
}

/// `docker` with a configuration of its own, so the user's is neither read for its context nor
/// changed; `None` when the CLI or its buildx plugin is missing.
fn docker_config(folder: &Path) -> Option<PathBuf> {
    let user = std::env::var("USERPROFILE").ok()?.replace('\\', "/");
    std::fs::write(
        folder.join("config.json"),
        format!(r#"{{"cliPluginsExtraDirs":["{user}/.docker/cli-plugins"]}}"#),
    )
    .expect("write");
    Command::new("docker")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["buildx", "version"])
        .env("DOCKER_CONFIG", folder)
        .output_in_time()
        .is_ok_and(|o| o.status.success())
        .then(|| folder.to_path_buf())
}

#[test]
fn docker_build_with_buildkit() {
    let (home, ctx) = (folder("home-api2"), folder("ctx-api2"));
    let Some(config) = docker_config(&folder("cli-api2")) else {
        return;
    };
    if !image(&home, &ctx) {
        return;
    }
    let pipe = format!("elfo_test_{}", std::process::id());
    let child = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["api", "-H", &format!("npipe:////./pipe/{pipe}")])
        .env("ELFO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn_in_time()
        .expect("start the server");
    let _server = Server {
        child,
        address: String::new(),
    };
    let begin = Instant::now();
    while std::fs::metadata(format!(r"\\.\pipe\{pipe}")).is_err() {
        assert!(begin.elapsed() < Duration::from_secs(20), "no server");
        std::thread::sleep(Duration::from_millis(50));
    }
    let (more, out) = (folder("more-api2"), folder("out-api2"));
    std::fs::write(more.join("extra"), "from a named context\n").expect("write");
    std::fs::write(ctx.join("token"), "s3cret\n").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM bb\nCOPY --from=more extra /extra\n\
         RUN --mount=type=secret,id=tok [\"/bin/busybox\", \"cp\", \"/run/secrets/tok\", \"/seen\"]\n\
         RUN --mount=type=ssh,required [\"/bin/busybox\", \"sh\", \"-c\", \
         \"(printf '\\\\0\\\\0\\\\0\\\\001\\\\013'; /bin/busybox sleep 1) \
         | /bin/busybox nc local:$SSH_AUTH_SOCK > /agent\"]\n",
    )
    .expect("write");
    let docker = |args: &[&str]| {
        Command::new("docker")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-H", &format!("npipe:////./pipe/{pipe}")])
            .args(args)
            .current_dir(&ctx)
            .env("DOCKER_CONFIG", &config)
            .env("BUILDX_CONFIG", config.join("buildx"))
            .env_remove("DOCKER_HOST")
            .env_remove("DOCKER_CONTEXT")
            .env_remove("DOCKER_BUILDKIT")
            .output_in_time()
            .expect("docker")
    };
    let context = format!("more={}", more.display());
    let secret = "id=tok,src=token";
    // `docker` serves an agent of its own with this key.
    let keys = folder("key-api2");
    let made = Command::new("ssh-keygen")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "elfo-test", "-f"])
        .arg(keys.join("key"))
        .status_in_time();
    assert!(made.is_ok_and(|s| s.success()), "ssh-keygen");
    let agent = format!("default={}", keys.join("key").display());
    let agent_key = agent.clone();
    let built = docker(&[
        "build",
        "--build-context",
        &context,
        "--secret",
        secret,
        "--ssh",
        &agent,
        "-t",
        "bk",
        ".",
    ]);
    assert!(built.status.success(), "{}", describe(&built));
    let out_arg = format!("type=local,dest={}", out.display());
    let built = docker(&[
        "build",
        "--build-context",
        &context,
        "--secret",
        secret,
        "--ssh",
        &agent,
        "-o",
        &out_arg,
        ".",
    ]);
    assert!(built.status.success(), "{}", describe(&built));
    let read = |name: &str| std::fs::read_to_string(out.join(name)).unwrap_or_default();
    assert_eq!(read("extra"), "from a named context\n");
    assert_eq!(read("seen"), "s3cret\n");
    // The agent's answer to "list your keys".
    let answer = std::fs::read(out.join("agent")).unwrap_or_default();
    assert!(
        answer.windows(11).any(|w| w == b"ssh-ed25519"),
        "{answer:?} {}",
        describe(&built)
    );
    // `elfo build` carries the bytes to the agent's pipe; the server's own stands for one.
    let agent = format!(r"default=\\.\pipe\{pipe}");
    std::fs::write(
        ctx.join("Agent.Dockerfile"),
        "FROM bb\n\
         RUN --mount=type=ssh,required [\"/bin/busybox\", \"sh\", \"-c\", \
         \"(printf 'GET /_ping HTTP/1.1\\\\r\\\\nHost: d\\\\r\\\\nConnection: close\\\\r\\\\n\\\\r\\\\n'; \
         /bin/busybox sleep 1) | /bin/busybox nc local:$SSH_AUTH_SOCK > /agent\"]\n",
    )
    .expect("write");
    let built = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args([
            "build",
            "-f",
            "Agent.Dockerfile",
            "--ssh",
            &agent,
            "-o",
            &out_arg,
            ".",
        ])
        .current_dir(&ctx)
        .env("ELFO_HOME", &home)
        .output_in_time()
        .expect("build");
    assert!(built.status.success(), "{}", describe(&built));
    assert!(read("agent").contains("200 OK"), "{:?}", read("agent"));
    // And it serves an agent of its own with a key file.
    std::fs::write(
        ctx.join("Key.Dockerfile"),
        "FROM bb\n\
         RUN --mount=type=ssh,required [\"/bin/busybox\", \"sh\", \"-c\", \
         \"(printf '\\\\0\\\\0\\\\0\\\\001\\\\013'; /bin/busybox sleep 1) \
         | /bin/busybox nc local:$SSH_AUTH_SOCK > /agent\"]\n",
    )
    .expect("write");
    let built = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["build", "-f", "Key.Dockerfile", "--ssh", &agent_key])
        .args(["-o", &out_arg, "."])
        .current_dir(&ctx)
        .env("ELFO_HOME", &home)
        .output_in_time()
        .expect("build");
    assert!(built.status.success(), "{}", describe(&built));
    let answer = std::fs::read(out.join("agent")).unwrap_or_default();
    assert!(
        answer.windows(9).any(|w| w == b"elfo-test") || answer.windows(3).any(|w| w == b"key"),
        "{answer:?} {}",
        describe(&built)
    );
    // A cache in a folder of the client: it goes and comes back through the session.
    let cache = folder("cache-api2").join("c");
    let to = format!("type=local,dest={}", cache.display());
    let from = format!("type=local,src={}", cache.display());
    for (flag, value) in [("--cache-to", &to), ("--cache-from", &from)] {
        let built = docker(&[
            "build",
            "--progress=plain",
            "--build-context",
            &context,
            "--secret",
            secret,
            "--ssh",
            &agent_key,
            flag,
            value,
            ".",
        ]);
        assert!(built.status.success(), "{}", describe(&built));
        let pruned = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(["builder", "prune", "-f"])
            .env("ELFO_HOME", &home)
            .output_in_time()
            .expect("prune");
        assert!(pruned.status.success(), "{}", describe(&pruned));
        if flag == "--cache-from" {
            let text = String::from_utf8_lossy(&built.stderr).to_string();
            assert!(text.contains("CACHED"), "{}", describe(&built));
            assert!(
                text.contains("importing cache manifest from"),
                "{}",
                describe(&built)
            );
        } else {
            assert!(
                String::from_utf8_lossy(&built.stderr)
                    .contains("exporting cache to client directory"),
                "{}",
                describe(&built)
            );
        }
    }
    // `docker run --device` with a CDI name, which the client sends as a device request.
    let specs = home.join("var").join("run").join("cdi");
    std::fs::create_dir_all(&specs).expect("specs");
    std::fs::write(
        specs.join("test.json"),
        r#"{"cdiVersion":"0.6.0","kind":"elfo.test/dev",
            "devices":[{"name":"a","containerEdits":{"env":["FROM_CDI=yes"]}}]}"#,
    )
    .expect("spec");
    let ran = docker(&[
        "run",
        "--rm",
        "--device",
        "elfo.test/dev=a",
        "bb",
        "sh",
        "-c",
        "echo $FROM_CDI",
    ]);
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        "yes\n",
        "{}",
        describe(&ran)
    );
    assert!(cache.join("index.json").is_file());
    // A failure shows the lines of the Dockerfile it happened at.
    std::fs::write(
        ctx.join("Failing.Dockerfile"),
        "FROM bb\n# why\nRUN [\"/bin/busybox\", \"false\"]\n",
    )
    .expect("write");
    let failed = docker(&["build", "-f", "Failing.Dockerfile", "."]);
    let text = String::from_utf8_lossy(&failed.stderr);
    assert!(
        !failed.status.success()
            && text.contains("Failing.Dockerfile:3")
            && text.contains("   3 | >>> RUN"),
        "{}",
        describe(&failed)
    );
    // The builder's cache and history.
    let said = |args: &[&str]| {
        let o = docker(args);
        assert!(o.status.success(), "{}", describe(&o));
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    said(&[
        "build",
        "--build-context",
        &context,
        "--secret",
        secret,
        "--ssh",
        &agent_key,
        ".",
    ]);
    let used = said(&["buildx", "du"]);
    assert!(!used.contains("Total:\t\t0B"), "{used}");
    assert!(
        !said(&["system", "df", "--format", "{{.Type}} {{.TotalCount}}"]).contains("Build Cache 0")
    );
    let format = ["buildx", "history", "ls", "--format", "{{.Ref}}"];
    let kept = said(&format);
    let last = kept.lines().next().expect("a build in the history");
    let last = last.rsplit('/').next().expect("its id");
    let logs = docker(&["buildx", "history", "logs", last]);
    assert!(
        String::from_utf8_lossy(&logs.stderr).contains("exporting"),
        "{}",
        describe(&logs)
    );
    said(&["buildx", "history", "rm", last]);
    assert!(!said(&format).contains(last));
    // A filter that matches nothing keeps everything.
    said(&["builder", "prune", "-f", "--filter", "id=nothing"]);
    assert_eq!(
        said(&["buildx", "du"]).lines().count(),
        used.lines().count()
    );
    said(&["builder", "prune", "-f"]);
    let used = said(&["buildx", "du"]);
    assert!(used.contains("Total:\t\t0B"), "{used}");
    let history = docker(&["history", "--format", "{{.CreatedBy}}", "bk"]);
    assert!(history.status.success(), "{}", describe(&history));
    assert!(
        String::from_utf8_lossy(&history.stdout).contains("COPY"),
        "{}",
        describe(&history)
    );
}

/// `WorkingDir` that the image lacks is made; an exec into a missing one fails as Docker's does.
#[test]
fn working_folder_and_environment_over_the_api() {
    let (home, ctx) = (folder("home-api-wd"), folder("ctx-api-wd"));
    if !image(&home, &ctx) {
        return;
    }
    let api = Server::start(&home);
    let (status, v) = api.json(
        "POST",
        "/containers/create?name=w",
        r#"{"Image":"bb","Cmd":["sleep","60"],"WorkingDir":"/api/dir","Env":["A=1"]}"#,
    );
    assert_eq!(status, 201, "{v}");
    assert_eq!(api.call("POST", "/containers/w/start", b"").0, 204);
    let exec = |body: &str| {
        let (status, v) = api.json("POST", "/containers/w/exec", body);
        assert_eq!(status, 201, "{v}");
        let id = v["Id"].as_str().expect("id").to_string();
        let out = frames(&api.hijack(&format!("/exec/{id}/start"), "{}", b""));
        let (_, v) = api.json("GET", &format!("/exec/{id}/json"), "");
        (out.0, out.1, v["ExitCode"].as_i64().expect("code"))
    };
    // The image has no `/etc/passwd`: `HOME` is `/`.
    let (out, err, code) = exec(
        r#"{"AttachStdout":true,"AttachStderr":true,"Cmd":["/bin/busybox","sh","-c","pwd; echo $A $B $HOME ${TERM-none}"],"Env":["B=2"]}"#,
    );
    assert_eq!((out.as_str(), code), ("/api/dir\n1 2 / none\n", 0), "{err}");
    let (_, err, code) = exec(
        r#"{"AttachStdout":true,"AttachStderr":true,"Cmd":["/bin/busybox","pwd"],"WorkingDir":"/missing"}"#,
    );
    assert_eq!(code, 127, "{err}");
    assert!(
        err.contains("chdir to cwd (\"/missing\") set in config.json failed"),
        "{err}"
    );
    assert_eq!(api.call("DELETE", "/containers/w?force=1", b"").0, 204);
}

/// Reads until `what` came, and returns all of it.
fn read_until(s: &mut TcpStream, what: &str) -> Vec<u8> {
    let (mut all, mut byte) = (Vec::new(), [0u8; 1]);
    while find(&all, what.as_bytes()).is_none() {
        let n = s.read(&mut byte).expect("output");
        let seen = String::from_utf8_lossy(&all).into_owned();
        assert_eq!(n, 1, "no {what:?} in {seen:?}");
        all.push(byte[0]);
    }
    all
}

/// A message of a client, masked.
fn message(kind: u8, data: &[u8]) -> Vec<u8> {
    let mask = [1u8, 2, 3, 4];
    let mut out = vec![0x80 | kind, 0x80 | data.len() as u8];
    out.extend_from_slice(&mask);
    out.extend(data.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
    out
}

/// The hijacked stream and the websocket of `attach`, with a terminal and without, and `exec`: the
/// streams, the input, the keys that detach and the errors of Docker's daemon.
#[test]
fn attaching_over_the_api() {
    let (home, ctx) = (folder("home-api-attach"), folder("ctx-api-attach"));
    if !image(&home, &ctx) {
        return;
    }
    let api = Server::start(&home);
    let create = |name: &str, body: &str| {
        let path = format!("/containers/create?name={name}");
        let (status, v) = api.json("POST", &path, &format!(r#"{{"Image":"bb",{body}}}"#));
        assert_eq!(status, 201, "{v}");
    };
    let start = |name: &str| {
        let path = format!("/containers/{name}/start");
        assert_eq!(api.call("POST", &path, b"").0, 204);
    };
    let running = |name: &str| {
        let (_, v) = api.json("GET", &format!("/containers/{name}/json"), "");
        v["State"]["Running"] == true
    };
    let all = "stream=1&stdin=1&stdout=1&stderr=1";

    // Without a terminal: each stream is its own, and the input stays open after the client's.
    create(
        "p",
        r#""OpenStdin":true,"Cmd":["sh","-c","echo up; read a; echo got=$a >&2; read b; exit 5"]"#,
    );
    let first = api.take_over(&format!("/containers/p/attach?{all}"), "");
    start("p");
    let mut first = first;
    read_until(&mut first, "up\n");
    let mut watcher = api.take_over("/containers/p/attach?stream=1&stderr=1", "");
    std::thread::sleep(Duration::from_millis(500));
    send_input(&mut first, b"one\n");
    let seen = read_until(&mut watcher, "got=one\n");
    assert_eq!(frames(&seen), (String::new(), "got=one\n".into()));
    std::thread::sleep(Duration::from_millis(500));
    assert!(running("p"));
    let (_, v) = api.json("GET", "/containers/p/json", "");
    assert_eq!(v["Config"]["OpenStdin"], true, "{v}");
    assert_eq!(v["Config"]["StdinOnce"], false, "{v}");
    // With what was written before.
    let seen = api.take_over(&format!("/containers/p/attach?logs=1&{all}"), "");
    let out = finish(seen, b"two\n");
    assert_eq!(frames(&out), ("up\n".into(), "got=one\n".into()));
    let (_, v) = api.json("POST", "/containers/p/wait", "");
    assert_eq!(v["StatusCode"], 5, "{v}");
    // The log alone, of one stream or of both.
    let written = |what: &str| frames(&api.call("GET", &format!("/containers/p/{what}"), b"").1);
    let both = ("up\n".to_string(), "got=one\n".to_string());
    assert_eq!(written("logs?stdout=1&stderr=1"), both);
    assert_eq!(written("logs?stdout=1"), (both.0.clone(), String::new()));
    assert_eq!(written("logs?stderr=1"), (String::new(), both.1.clone()));
    let mut end = Vec::new();
    api.take_over("/containers/p/attach?logs=1&stderr=1", "")
        .read_to_end(&mut end)
        .expect("the end");
    assert_eq!(frames(&end), (String::new(), both.1));

    // With one: raw, and the keys end the attachment alone.
    create(
        "t",
        r#""OpenStdin":true,"StdinOnce":true,"Tty":true,"Env":["PS1=READY> "],"Cmd":["sh"]"#,
    );
    let (status, v) = api.json("POST", "/containers/t/attach?detachKeys=ctrl-1", "");
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["message"], "Invalid detach keys (ctrl-1) provided");
    let mut t = api.take_over(&format!("/containers/t/attach?{all}"), "");
    start("t");
    read_until(&mut t, "READY> ");
    t.write_all(b"echo a$((1+1))\r").expect("type");
    read_until(&mut t, "a2");
    t.write_all(&[0x10, 0x11]).expect("type");
    t.read_to_end(&mut Vec::new()).expect("the end");
    assert!(running("t"));

    // The websocket: all of the streams in an old version, whatever is asked.
    let mut w = api.send("GET /v1.41/containers/t/attach/ws?stream=1", b"");
    w.write_all(
        b"Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
          Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
    )
    .expect("send");
    let head = String::from_utf8(read_until(&mut w, "\r\n\r\n")).expect("text");
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    // Of the example in RFC 6455.
    assert!(head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{head}");
    w.write_all(&message(9, b"there?")).expect("ping");
    read_until(&mut w, "there?");
    w.write_all(&message(1, b"echo b$((1+1))\r")).expect("type");
    read_until(&mut w, "b2");
    w.write_all(&message(2, &[0x10, 0x11])).expect("type");
    let mut end = Vec::new();
    w.read_to_end(&mut end).expect("the end");
    assert!(end.ends_with(&[0x88, 2, 3, 0xe8]), "{end:?}");
    assert!(running("t"));

    // The command of an `exec` goes on, and how it ends is known.
    let body = r#"{"Tty":true,"AttachStdin":true,"AttachStdout":true,"DetachKeys":"ctrl-x",
        "Cmd":["/bin/busybox","sh","-c","echo up; /bin/busybox sleep 2; exit 7"]}"#;
    let (_, v) = api.json("POST", "/containers/t/exec", body);
    let id = v["Id"].as_str().expect("exec id").to_string();
    let mut e = api.take_over(&format!("/exec/{id}/start"), r#"{"Tty":true}"#);
    read_until(&mut e, "up");
    e.write_all(&[0x18]).expect("type");
    e.read_to_end(&mut Vec::new()).expect("the end");
    let progress = || api.json("GET", &format!("/exec/{id}/json"), "").1;
    assert_eq!(progress()["Running"], true);
    let begin = Instant::now();
    while progress()["Running"] == true && begin.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(progress()["ExitCode"], 7);

    let t = api.take_over(&format!("/containers/t/attach?{all}"), "");
    let mut t = t;
    std::thread::sleep(Duration::from_millis(500));
    t.write_all(b"exit 4\r").expect("type");
    t.read_to_end(&mut Vec::new()).expect("the end");
    let (_, v) = api.json("POST", "/containers/t/wait", "");
    assert_eq!(v["StatusCode"], 4, "{v}");

    // Between two runs.
    create(
        "r",
        r#""Cmd":["false"],"HostConfig":{"RestartPolicy":{"Name":"always"}}"#,
    );
    start("r");
    let begin = Instant::now();
    loop {
        let (status, v) = api.json("POST", "/containers/r/attach?stream=0", "");
        if status == 409 {
            let expected = "container r is restarting, wait until the container is running";
            assert_eq!(v["message"], expected);
            break;
        }
        assert!(begin.elapsed() < Duration::from_secs(60), "{status} {v}");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(api.call("DELETE", "/containers/r?force=1", b"").0, 204);
}

#[test]
fn network_of_another_container_over_the_api() {
    let (home, ctx) = (folder("home-apinet"), folder("ctx-apinet"));
    if !image(&home, &ctx) {
        return;
    }
    let server = Server::start(&home);
    let joined =
        r#"{"Image":"bb","Cmd":["true"],"HostConfig":{"NetworkMode":"container:elfonc-api"}}"#;
    let (status, v) = server.json("POST", "/containers/create?name=elfonc-apij", joined);
    assert!(status >= 400, "{status} {v}");
    assert!(
        v.to_string().contains("No such container: elfonc-api"),
        "{v}"
    );
    let target = r#"{"Image":"bb","Cmd":["timeout","-k","5","100","/bin/busybox","sleep","90"]}"#;
    let (status, v) = server.json("POST", "/containers/create?name=elfonc-api", target);
    assert_eq!(status, 201, "{v}");
    let id = v["Id"].as_str().expect("id").to_string();
    let (status, v) = server.json("POST", "/containers/create?name=elfonc-apij", joined);
    assert_eq!(status, 201, "{v}");
    let aliased = r#"{"Image":"bb","HostConfig":{"NetworkMode":"container:elfonc-api"},
        "NetworkingConfig":{"EndpointsConfig":{"x":{"Aliases":["y"]}}}}"#;
    let (status, v) = server.json("POST", "/containers/create?name=elfonc-apia", aliased);
    assert_eq!(status, 400, "{v}");
    assert!(
        v.to_string()
            .contains("alias is supported only for containers in user defined"),
        "{v}"
    );
    let (status, body) = server.call("POST", "/containers/elfonc-apij/start", b"");
    let said = String::from_utf8_lossy(&body);
    assert!(
        status == 409 && said.contains("cannot join network of a non running container"),
        "{status} {said}"
    );
    let with_port = r#"{"Image":"bb","HostConfig":{"NetworkMode":"container:elfonc-api",
        "PortBindings":{"80/tcp":[{"HostPort":"8080"}]}}}"#;
    let (status, v) = server.json("POST", "/containers/create?name=elfonc-apip", with_port);
    assert!(status >= 400, "{status} {v}");
    assert!(v.to_string().contains("port publishing"), "{v}");
    let (status, body) = server.call("POST", "/containers/elfonc-api/start", b"");
    assert_eq!(status, 204, "{}", String::from_utf8_lossy(&body));
    let (status, body) = server.call("POST", "/containers/elfonc-apij/start", b"");
    assert_eq!(status, 204, "{}", String::from_utf8_lossy(&body));
    let (_, v) = server.json("GET", "/containers/elfonc-apij/json", "");
    assert_eq!(v["HostConfig"]["NetworkMode"], format!("container:{id}"));
    assert_eq!(v["NetworkSettings"]["Networks"], serde_json::json!({}));
    let (status, _) = server.call("DELETE", "/containers/elfonc-apij?force=1", b"");
    assert_eq!(status, 204);
    let (status, _) = server.call("DELETE", "/containers/elfonc-api?force=1", b"");
    assert_eq!(status, 204);
}
