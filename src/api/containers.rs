//! `/containers/*` and `/exec/*`.

use super::http::{self, Chunked, Connection, Request};
use super::net::{Stream, Writer};
use super::{Failure, Reply, State, command, json_body, run, strings, watch};
use crate::containers as c;
use crate::{engine, images};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A run of a container as the server follows it: what clients typed before it started and how
/// it ended (a `--rm` container leaves no record behind).
pub struct Started {
    input: Mutex<Option<Sender<Vec<u8>>>>,
    output: Mutex<Option<Receiver<Vec<u8>>>>,
    launched: AtomicBool,
    exit: Mutex<Option<i32>>,
    ended: Condvar,
}

impl Started {
    fn new() -> Arc<Started> {
        let (tx, rx) = channel();
        Arc::new(Started {
            input: Mutex::new(Some(tx)),
            output: Mutex::new(Some(rx)),
            launched: AtomicBool::new(false),
            exit: Mutex::new(None),
            ended: Condvar::new(),
        })
    }

    fn exit(&self) -> Option<i32> {
        *self.exit.lock().expect("exit")
    }
}

/// The current run of `name`: a finished one is forgotten.
fn current(state: &State, name: &str) -> Arc<Started> {
    let mut all = state.containers.lock().expect("containers");
    let entry = all.entry(name.to_string()).or_insert_with(Started::new);
    if entry.exit().is_some() {
        *entry = Started::new();
    }
    entry.clone()
}

/// The record a request names, by name or id.
fn find(id: &str) -> Result<String, Failure> {
    c::resolve(id).ok_or_else(|| Failure(404, format!("No such container: {id}")))
}

pub fn route(
    state: &Arc<State>,
    req: &Request,
    conn: &mut Connection,
    s: &Stream,
    rest: &[&str],
) -> Reply {
    let method = req.method.as_str();
    match (method, rest) {
        ("GET", ["json"]) => Ok(http::respond_json(s, 200, &list(req))?),
        ("POST", ["create"]) => create(req, conn, s),
        ("POST", ["prune"]) => prune(s, req),
        ("GET", [id, "json"]) => Ok(http::respond_json(s, 200, &inspect(&find(id)?)?)?),
        ("POST", [id, "start"]) => start(state, &find(id)?, s),
        ("POST", [id, what @ ("stop" | "restart")]) => stop(state, req, &find(id)?, what, s),
        ("POST", [id, "kill"]) => {
            let name = find(id)?;
            if c::running(&name).is_none() {
                return Err(Failure(409, format!("container {name} is not running")));
            }
            let signal = req.param("signal").unwrap_or("KILL");
            run(&["kill", "--signal", signal, &name])?;
            done(s, 204)
        }
        ("POST", [id, what @ ("pause" | "unpause")]) => {
            run(&[what, &find(id)?.as_str()])?;
            done(s, 204)
        }
        ("POST", [id, "rename"]) => {
            let new = req
                .param("name")
                .ok_or_else(|| Failure(400, "no name".into()))?;
            run(&["rename", &find(id)?, new.trim_start_matches('/')])?;
            done(s, 204)
        }
        ("POST", [id, "update"]) => update(req, conn, s, &find(id)?),
        ("POST", [id, "wait"]) => wait(state, req, &find(id)?, s),
        ("DELETE", [id]) => {
            let name = find(id)?;
            if c::running(&name).is_some() && !req.flag("force") {
                return Err(Failure(
                    409,
                    format!(
                        "cannot remove container \"/{name}\": container is running: stop the container before removing or force remove"
                    ),
                ));
            }
            let mut args = vec!["rm"];
            if req.flag("force") {
                args.push("-f");
            }
            if req.flag("v") {
                args.push("-v");
            }
            args.push(&name);
            run(&args)?;
            state.containers.lock().expect("containers").remove(&name);
            forget(&mut state.execs.lock().expect("execs"), &name);
            done(s, 204)
        }
        ("GET", [id, "logs"]) => logs(req, &find(id)?, s),
        ("POST", [id, "attach"]) => attach(state, req, conn, s, &find(id)?),
        ("POST", [id, "resize"]) => {
            let (h, w) = (req.param("h").unwrap_or("0"), req.param("w").unwrap_or("0"));
            let (rows, cols) = (h.parse().unwrap_or(0), w.parse().unwrap_or(0));
            engine::resize(&find(id)?, rows, cols);
            done(s, 200)
        }
        ("GET", [id, "top"]) => top(req, &find(id)?, s),
        ("GET", [id, "stats"]) => stats(req, &find(id)?, s),
        ("GET", [id, "changes"]) => changes(&find(id)?, s),
        ("GET", [id, "export"]) => {
            let out = command(&["export", &find(id)?]).output()?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
            }
            Ok(http::respond(s, 200, "application/x-tar", "", &out.stdout)?)
        }
        ("GET" | "HEAD", [id, "archive"]) => archive_out(req, &find(id)?, s),
        ("PUT", [id, "archive"]) => archive_in(req, conn, &find(id)?, s),
        ("POST", [id, "exec"]) => exec_create(state, req, conn, s, &find(id)?),
        _ => Err(Failure(404, "page not found".into())),
    }
}

fn done(s: &Stream, status: u16) -> Reply {
    Ok(http::respond(s, status, "text/plain", "", b"")?)
}

// ---- create --------------------------------------------------------------------------------

/// The `docker run` options and the exact values that stand for the body of a create request.
fn options(body: &Value) -> Result<(Vec<String>, Map<String, Value>), Failure> {
    let mut args: Vec<String> = Vec::new();
    let mut svc = Map::new();
    let host = &body["HostConfig"];
    let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    for (value, flag) in [
        (&body["Hostname"], "--hostname"),
        (&body["Domainname"], "--domainname"),
        (&body["User"], "--user"),
        (&body["WorkingDir"], "--workdir"),
        (&body["StopSignal"], "--stop-signal"),
        (&body["MacAddress"], "--mac-address"),
        (&host["CpusetCpus"], "--cpuset-cpus"),
        (&host["CpusetMems"], "--cpuset-mems"),
        (&host["PidMode"], "--pid"),
        (&host["IpcMode"], "--ipc"),
        (&host["UTSMode"], "--uts"),
        (&host["UsernsMode"], "--userns"),
        (&host["CgroupParent"], "--cgroup-parent"),
        (&host["Isolation"], "--isolation"),
    ] {
        match text(value) {
            // What the Docker CLI sends when nothing was asked.
            Some(v) if flag == "--ipc" && (v == "private" || v == "shareable") => {}
            Some(v) => args.push(format!("{flag}={v}")),
            None => {}
        }
    }
    for (value, flag) in [
        (&host["Memory"], "--memory"),
        (&host["MemoryReservation"], "--memory-reservation"),
        (&host["MemorySwap"], "--memory-swap"),
        (&host["CpuShares"], "--cpu-shares"),
        (&host["CpuQuota"], "--cpu-quota"),
        (&host["CpuPeriod"], "--cpu-period"),
        (&host["PidsLimit"], "--pids-limit"),
        (&host["ShmSize"], "--shm-size"),
        (&host["OomScoreAdj"], "--oom-score-adj"),
        (&host["BlkioWeight"], "--blkio-weight"),
        (&body["StopTimeout"], "--stop-timeout"),
    ] {
        if let Some(n) = value.as_i64().filter(|&n| n != 0) {
            args.push(format!("{flag}={n}"));
        }
    }
    // The Docker CLI sends these as they are; the empty ones are the defaults.
    for (value, flag) in [
        (&host["Runtime"], "--runtime"),
        (&host["CgroupnsMode"], "--cgroupns"),
    ] {
        if let Some(v) = value.as_str().filter(|v| !v.is_empty()) {
            args.push(format!("{flag}={v}"));
        }
    }
    for (value, flag) in [
        (&host["Annotations"], "--annotation"),
        (&host["StorageOpt"], "--storage-opt"),
    ] {
        for (k, v) in value.as_object().into_iter().flatten() {
            args.push(format!("{flag}={k}={}", v.as_str().unwrap_or("")));
        }
    }
    if let Some(n) = host["NanoCpus"].as_u64().filter(|&n| n > 0) {
        args.push(format!("--cpus={}", n as f64 / 1e9));
    }
    for (value, flag) in [
        (&body["Tty"], "--tty"),
        (&body["OpenStdin"], "--interactive"),
        (&host["Privileged"], "--privileged"),
        (&host["ReadonlyRootfs"], "--read-only"),
        (&host["PublishAllPorts"], "--publish-all"),
        (&host["AutoRemove"], "--rm"),
        (&host["Init"], "--init"),
        (&host["OomKillDisable"], "--oom-kill-disable"),
    ] {
        if value.as_bool() == Some(true) {
            args.push(flag.to_string());
        }
    }
    for (value, flag) in [
        (&host["Binds"], "--volume"),
        (&host["CapAdd"], "--cap-add"),
        (&host["CapDrop"], "--cap-drop"),
        (&host["SecurityOpt"], "--security-opt"),
        (&host["Dns"], "--dns"),
        (&host["DnsOptions"], "--dns-option"),
        (&host["DnsSearch"], "--dns-search"),
        (&host["ExtraHosts"], "--add-host"),
        (&host["GroupAdd"], "--group-add"),
        (&host["Links"], "--link"),
        (&host["VolumesFrom"], "--volumes-from"),
        (&host["DeviceCgroupRules"], "--device-cgroup-rule"),
    ] {
        args.extend(strings(value).into_iter().map(|v| format!("{flag}={v}")));
    }
    for key in body["ExposedPorts"]
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
    {
        args.push(format!("--expose={key}"));
    }
    for key in body["Volumes"].as_object().into_iter().flat_map(Map::keys) {
        args.push(format!("--volume={key}"));
    }
    for (port, bindings) in host["PortBindings"].as_object().into_iter().flatten() {
        for b in bindings.as_array().into_iter().flatten() {
            let ip = b["HostIp"].as_str().unwrap_or("");
            let hp = b["HostPort"].as_str().unwrap_or("");
            args.push(match (ip, hp) {
                ("", "") => format!("--publish={port}"),
                ("", hp) => format!("--publish={hp}:{port}"),
                (ip, hp) => format!("--publish={ip}:{hp}:{port}"),
            });
        }
    }
    for m in host["Mounts"].as_array().into_iter().flatten() {
        let kind = m["Type"].as_str().unwrap_or("volume");
        let target = m["Target"].as_str().unwrap_or("");
        let mut spec = format!("type={kind},target={target}");
        if let Some(src) = text(&m["Source"]) {
            spec.push_str(&format!(",source={src}"));
        }
        if m["ReadOnly"].as_bool() == Some(true) {
            spec.push_str(",readonly");
        }
        if let Some(n) = m["TmpfsOptions"]["SizeBytes"].as_u64().filter(|&n| n > 0) {
            spec.push_str(&format!(",tmpfs-size={n}"));
        }
        if let Some(n) = m["TmpfsOptions"]["Mode"].as_u64().filter(|&n| n > 0) {
            spec.push_str(&format!(",tmpfs-mode={n:o}"));
        }
        if m["VolumeOptions"]["NoCopy"].as_bool() == Some(true) {
            spec.push_str(",volume-nocopy");
        }
        if let Some(sub) = text(&m["VolumeOptions"]["Subpath"]) {
            spec.push_str(&format!(",volume-subpath={sub}"));
        }
        args.push(format!("--mount={spec}"));
    }
    for (path, opts) in host["Tmpfs"].as_object().into_iter().flatten() {
        match text(opts) {
            Some(o) => args.push(format!("--tmpfs={path}:{o}")),
            None => args.push(format!("--tmpfs={path}")),
        }
    }
    for d in host["Devices"].as_array().into_iter().flatten() {
        args.push(format!(
            "--device={}:{}:{}",
            d["PathOnHost"].as_str().unwrap_or(""),
            d["PathInContainer"].as_str().unwrap_or(""),
            d["CgroupPermissions"].as_str().unwrap_or("rwm")
        ));
    }
    // `--gpus` and the CDI names of `--device`.
    for request in host["DeviceRequests"].as_array().into_iter().flatten() {
        if request["Driver"] == "cdi" {
            for id in request["DeviceIDs"].as_array().into_iter().flatten() {
                args.push(format!("--device={}", id.as_str().unwrap_or("")));
            }
        } else {
            args.push("--gpus=all".to_string());
        }
    }
    for u in host["Ulimits"].as_array().into_iter().flatten() {
        args.push(format!(
            "--ulimit={}={}:{}",
            u["Name"].as_str().unwrap_or(""),
            u["Soft"].as_i64().unwrap_or(0),
            u["Hard"].as_i64().unwrap_or(0)
        ));
    }
    for (k, v) in host["Sysctls"].as_object().into_iter().flatten() {
        args.push(format!("--sysctl={k}={}", v.as_str().unwrap_or("")));
    }
    if let Some(kind) = text(&host["LogConfig"]["Type"]) {
        args.push(format!("--log-driver={kind}"));
        for (k, v) in host["LogConfig"]["Config"]
            .as_object()
            .into_iter()
            .flatten()
        {
            args.push(format!("--log-opt={k}={}", v.as_str().unwrap_or("")));
        }
    }
    if let Some(policy) = text(&host["RestartPolicy"]["Name"]).filter(|p| p != "no") {
        match host["RestartPolicy"]["MaximumRetryCount"].as_u64() {
            Some(n) if n > 0 => args.push(format!("--restart={policy}:{n}")),
            _ => args.push(format!("--restart={policy}")),
        }
    }
    networks(body, &mut args);
    exact_values(body, &mut args, &mut svc);
    Ok((args, svc))
}

fn networks(body: &Value, args: &mut Vec<String>) {
    let mode = body["HostConfig"]["NetworkMode"].as_str().unwrap_or("");
    let special = matches!(mode, "" | "default" | "bridge");
    if mode == "host" || mode == "none" || mode.starts_with("container:") {
        args.push(format!("--network={mode}"));
        return;
    }
    let mut names: Vec<&str> = if special { Vec::new() } else { vec![mode] };
    let endpoints = body["NetworkingConfig"]["EndpointsConfig"].as_object();
    for name in endpoints.into_iter().flat_map(Map::keys) {
        if !matches!(name.as_str(), "default" | "bridge" | "host" | "none")
            && !names.contains(&name.as_str())
        {
            names.push(name);
        }
    }
    for name in names {
        args.push(format!("--network={name}"));
        let Some(e) = endpoints.and_then(|m| m.get(name)) else {
            continue;
        };
        args.extend(
            strings(&e["Aliases"])
                .into_iter()
                .map(|a| format!("--network-alias={a}")),
        );
        if let Some(ip) = e["IPAMConfig"]["IPv4Address"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            args.push(format!("--ip={ip}"));
        }
        if let Some(ip) = e["IPAMConfig"]["IPv6Address"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            args.push(format!("--ip6={ip}"));
        }
    }
}

/// Lists and maps that must arrive as they are, without going through option syntax.
fn exact_values(body: &Value, args: &mut Vec<String>, svc: &mut Map<String, Value>) {
    for (from, key) in [("Entrypoint", "entrypoint"), ("Cmd", "command")] {
        if body[from].is_array() {
            let mut list = strings(&body[from]);
            // `[""]` clears what the image defines.
            if list == [""] {
                list.clear();
            }
            svc.insert(key.into(), json!(list));
        }
    }
    let env = strings(&body["Env"]);
    if !env.is_empty() {
        svc.insert("environment".into(), json!(env));
    }
    if let Some(labels) = body["Labels"].as_object().filter(|m| !m.is_empty()) {
        svc.insert("labels".into(), Value::Object(labels.clone()));
    }
    let health = &body["Healthcheck"];
    let test = strings(&health["Test"]);
    if test.first().is_some_and(|t| t == "NONE") {
        args.push("--no-healthcheck".into());
        return;
    }
    let nanos = |k: &str| {
        health[k]
            .as_u64()
            .filter(|&n| n > 0)
            .map(|n| format!("{}ms", n / 1_000_000))
    };
    let mut h = Map::new();
    if !test.is_empty() {
        h.insert("test".into(), json!(test));
    }
    for (from, key) in [
        ("Interval", "interval"),
        ("Timeout", "timeout"),
        ("StartPeriod", "start_period"),
        ("StartInterval", "start_interval"),
    ] {
        if let Some(v) = nanos(from) {
            h.insert(key.into(), json!(v));
        }
    }
    if let Some(n) = health["Retries"].as_u64().filter(|&n| n > 0) {
        h.insert("retries".into(), json!(n));
    }
    if !h.is_empty() {
        svc.insert("healthcheck".into(), Value::Object(h));
    }
}

fn create(req: &Request, conn: &mut Connection, s: &Stream) -> Reply {
    let body = json_body(conn, req)?;
    let image = body["Image"]
        .as_str()
        .filter(|i| !i.is_empty())
        .ok_or_else(|| Failure(400, "no image".into()))?;
    // Creating does not download: the client pulls and asks again.
    images::resolve(image).map_err(|_| Failure(404, format!("No such image: {image}")))?;
    let (options, svc) = options(&body)?;
    let mut args = vec!["create".to_string(), "--pull=never".into()];
    let name = req
        .param("name")
        .map(|n| n.trim_start_matches('/').to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(c::generate_name);
    args.push(format!("--name={name}"));
    args.extend(options);
    if !svc.is_empty() {
        args.push(format!("--x-elfo-service={}", Value::Object(svc)));
    }
    args.push(image.to_string());
    let out = command(&args).output()?;
    let errors = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(errors.into_owned().into());
    }
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let warnings: Vec<&str> = errors
        .lines()
        .filter_map(|l| l.strip_prefix("[loader] warning: "))
        .collect();
    if body["OpenStdin"].as_bool() == Some(true) {
        c::set_spec(&name, "stdin", "1");
    }
    Ok(http::respond_json(
        s,
        201,
        &json!({"Id": id, "Warnings": warnings}),
    )?)
}

fn update(req: &Request, conn: &mut Connection, s: &Stream, name: &str) -> Reply {
    let body = json_body(conn, req)?;
    let mut args = vec!["update".to_string()];
    for (key, flag) in [
        ("Memory", "--memory"),
        ("MemoryReservation", "--memory-reservation"),
        ("MemorySwap", "--memory-swap"),
        ("CpuShares", "--cpu-shares"),
        ("CpuQuota", "--cpu-quota"),
        ("CpuPeriod", "--cpu-period"),
        ("PidsLimit", "--pids-limit"),
    ] {
        if let Some(n) = body[key].as_i64().filter(|&n| n != 0) {
            args.push(format!("{flag}={n}"));
        }
    }
    if let Some(n) = body["NanoCpus"].as_u64().filter(|&n| n > 0) {
        args.push(format!("--cpus={}", n as f64 / 1e9));
    }
    if let Some(v) = body["CpusetCpus"].as_str().filter(|v| !v.is_empty()) {
        args.push(format!("--cpuset-cpus={v}"));
    }
    if let Some(p) = body["RestartPolicy"]["Name"]
        .as_str()
        .filter(|p| !p.is_empty())
    {
        args.push(format!("--restart={p}"));
    }
    args.push(name.to_string());
    run(&args)?;
    Ok(http::respond_json(s, 200, &json!({"Warnings": []}))?)
}

// ---- start / stop / wait -------------------------------------------------------------------

/// Starts it as `start` does, keeping the input open for `attach` and watching how it ends.
fn launch(state: &State, name: &str) -> Result<(), Failure> {
    let run = current(state, name);
    let stdin = c::spec(name).get("stdin").is_some_and(|v| v == "1");
    let mut child = c::start_with(
        name,
        true,
        if stdin { Stdio::piped() } else { Stdio::null() },
    )?;
    run.launched.store(true, SeqCst);
    if let (Some(mut pipe), Some(typed)) =
        (child.stdin.take(), run.output.lock().expect("in").take())
    {
        std::thread::spawn(move || {
            // An empty piece is the end of the input.
            for piece in typed {
                if piece.is_empty() || pipe.write_all(&piece).is_err() {
                    break;
                }
            }
        });
    }
    std::thread::spawn(move || {
        let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(137);
        *run.exit.lock().expect("exit") = Some(code);
        run.ended.notify_all();
    });
    Ok(())
}

fn start(state: &State, name: &str, s: &Stream) -> Reply {
    if c::running(name).is_some() {
        return done(s, 304);
    }
    launch(state, name)?;
    done(s, 204)
}

fn stop(state: &State, req: &Request, name: &str, what: &str, s: &Stream) -> Reply {
    let running = c::running(name);
    if what == "stop" && running.is_none() {
        return done(s, 304);
    }
    if let Some(id) = running {
        if what == "restart" {
            crate::status::restarting(id);
        }
        let mut args = vec!["stop".to_string()];
        if let Some(t) = req.param("t") {
            args.push(format!("--time={t}"));
        }
        if let Some(sig) = req.param("signal") {
            args.push(format!("--signal={sig}"));
        }
        args.push(name.to_string());
        run(&args)?;
    }
    if what == "restart" {
        launch(state, name)?;
        engine::announce(Some(name), "restart");
    }
    done(s, 204)
}

/// Waits for the end of the current (or next) run and returns its exit code.
fn exit_code(run: &Started, name: &str, condition: &str) -> i64 {
    let recorded = |key: &str| c::read(name).get(key).cloned();
    let before = recorded("finished");
    let mut seen = false;
    loop {
        if let Some(code) = run.exit() {
            return i64::from(code);
        }
        let running = c::running(name).is_some();
        seen |= running;
        let over =
            !running && (seen || condition == "not-running" || recorded("finished") != before);
        // A run started here is waited for, so that its code is the real one.
        if over && !run.launched.load(SeqCst) {
            return recorded("exit").and_then(|e| e.parse().ok()).unwrap_or(0);
        }
        if !c::exists(name) && !run.launched.load(SeqCst) {
            return 0;
        }
        let guard = run.exit.lock().expect("exit");
        if guard.is_none() {
            let _ = run.ended.wait_timeout(guard, Duration::from_millis(20));
        }
    }
}

fn wait(state: &State, req: &Request, name: &str, s: &Stream) -> Reply {
    let condition = req.param("condition").unwrap_or("not-running");
    let run = current(state, name);
    // The client starts the container once it has seen the headers.
    let out = Chunked::start(s, "application/json")?;
    let code = exit_code(&run, name, condition);
    if condition == "removed" {
        let begin = Instant::now();
        while c::exists(name) && begin.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    out.json(&json!({"StatusCode": code}))?;
    Ok(out.end()?)
}

fn prune(s: &Stream, req: &http::Request) -> Reply {
    // The command knows the filters (`label`, `until`); one it does not know is refused, never
    // taken for "everything".
    let mut args = vec!["container".to_string(), "prune".into(), "-f".into()];
    for (k, v) in req.filters() {
        args.push("--filter".into());
        args.push(format!("{k}={v}"));
    }
    let text = run(&args)?;
    let deleted: Vec<&str> = text
        .lines()
        .skip_while(|l| !l.starts_with("Deleted Containers"))
        .skip(1)
        .take_while(|l| !l.is_empty())
        .collect();
    Ok(http::respond_json(
        s,
        200,
        &json!({"ContainersDeleted": deleted, "SpaceReclaimed": 0}),
    )?)
}

// ---- inspect and list ----------------------------------------------------------------------

/// The service a container runs, as written in its file.
pub fn inspect(name: &str) -> Result<Value, Failure> {
    let mut v = engine::inspect_json(name)
        .ok_or_else(|| Failure(404, format!("No such container: {name}")))?;
    let spec = c::spec(name);
    let svc = engine::service_doc(name);
    let image = v["Image"].as_str().unwrap_or("").to_string();
    let config = images::inspect_json(&image).unwrap_or(Value::Null);
    let image_config = &config["Config"];
    let list = |x: &Value| -> Option<Vec<String>> {
        match x {
            Value::Array(_) => Some(strings(x)),
            Value::String(s) => Some(s.split_whitespace().map(str::to_string).collect()),
            _ => None,
        }
    };
    let entrypoint =
        list(&svc["entrypoint"]).unwrap_or_else(|| strings(&image_config["Entrypoint"]));
    let cmd = list(&svc["command"]).unwrap_or_else(|| {
        if svc["entrypoint"].is_null() {
            strings(&image_config["Cmd"])
        } else {
            Vec::new()
        }
    });
    let mut env = strings(&image_config["Env"]);
    for (k, val) in engine::pairs(&svc["environment"]) {
        env.retain(|e| e.split('=').next() != Some(k.as_str()));
        env.push(format!("{k}={val}"));
    }
    let mut labels: Map<String, Value> = image_config["Labels"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    labels.extend(
        v["Config"]["Labels"]
            .as_object()
            .cloned()
            .unwrap_or_default(),
    );
    let tty = svc["tty"].as_bool().unwrap_or(false);
    let mut argv = entrypoint.clone();
    argv.extend(cmd.iter().cloned());
    v["Path"] = json!(argv.first().cloned().unwrap_or_default());
    v["Args"] = json!(argv.iter().skip(1).collect::<Vec<_>>());
    v["Image"] = config["Id"].clone();
    let text = |key: &str, image_key: &str| {
        svc[key]
            .as_str()
            .or_else(|| image_config[image_key].as_str())
            .unwrap_or("")
            .to_string()
    };
    let exposed: Vec<String> = image_config["ExposedPorts"]
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
        .cloned()
        .chain(strings(&svc["expose"]).into_iter().map(|p| {
            if p.contains('/') {
                p
            } else {
                format!("{p}/tcp")
            }
        }))
        .collect();
    let c_config = &mut v["Config"];
    c_config["Image"] = json!(image);
    c_config["Env"] = json!(env);
    c_config["Cmd"] = json!(cmd);
    c_config["Entrypoint"] = json!(entrypoint);
    c_config["Labels"] = Value::Object(labels);
    c_config["Tty"] = json!(tty);
    c_config["OpenStdin"] = json!(spec.contains_key("stdin"));
    c_config["User"] = json!(text("user", "User"));
    c_config["WorkingDir"] = json!(text("working_dir", "WorkingDir"));
    c_config["ExposedPorts"] =
        Value::Object(exposed.iter().map(|p| (p.clone(), json!({}))).collect());
    let mut ports: Map<String, Value> = exposed.into_iter().map(|p| (p, Value::Null)).collect();
    ports.extend(
        v["HostConfig"]["PortBindings"]
            .as_object()
            .cloned()
            .unwrap_or_default(),
    );
    let networks: Vec<String> = spec
        .get("networks")
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|l| {
            l.as_array().map(|a| {
                a.iter()
                    .filter_map(|n| n["name"].as_str().map(str::to_string))
                    .collect()
            })
        })
        .unwrap_or_default();
    let mode = svc["network_mode"]
        .as_str()
        .map(str::to_string)
        .or_else(|| networks.first().cloned())
        .unwrap_or_else(|| "bridge".into());
    let endpoint = json!({
        "IPAddress": v["NetworkSettings"]["IPAddress"],
        "IPPrefixLen": 16,
        "Gateway": "",
        "MacAddress": v["NetworkSettings"]["MacAddress"],
        "Aliases": [],
        "NetworkID": "",
    });
    let listed = if networks.is_empty() {
        vec![mode.clone()]
    } else {
        networks
    };
    v["NetworkSettings"]["Ports"] = Value::Object(ports);
    v["NetworkSettings"]["Networks"] =
        Value::Object(listed.into_iter().map(|n| (n, endpoint.clone())).collect());
    v["HostConfig"]["NetworkMode"] = json!(mode);
    v["Mounts"] = json!(mounts(&svc));
    v["Driver"] = json!("elfo-ram");
    v["Platform"] = json!("linux");
    Ok(v)
}

fn mounts(svc: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for v in svc["volumes"].as_array().into_iter().flatten() {
        let (kind, source, target, read_only) = match v {
            Value::String(s) => {
                // `C:\host:/guest:ro`: the guest path starts at the last `:/`.
                let (spec, ro) = match s.strip_suffix(":ro") {
                    Some(x) => (x, true),
                    None => (s.strip_suffix(":rw").unwrap_or(s), false),
                };
                match spec.rfind(":/") {
                    Some(i) => {
                        let source = &spec[..i];
                        let kind = if source.contains(['/', '\\']) {
                            "bind"
                        } else {
                            "volume"
                        };
                        (kind, source, &spec[i + 1..], ro)
                    }
                    None => ("volume", "", spec, ro),
                }
            }
            _ => (
                v["type"].as_str().unwrap_or("volume"),
                v["source"].as_str().unwrap_or(""),
                v["target"].as_str().unwrap_or(""),
                v["read_only"].as_bool().unwrap_or(false),
            ),
        };
        let mut m = json!({"Type": kind, "Source": source, "Destination": target, "RW": !read_only, "Mode": ""});
        if kind == "volume" && !source.is_empty() {
            m["Name"] = json!(source);
        }
        out.push(m);
    }
    out
}

/// Whether a container passes the `filters` of a list: the values of one key are alternatives,
/// except labels, which must all match.
fn passes(v: &Value, filters: &[(String, String)]) -> bool {
    let name = v["Name"].as_str().unwrap_or("").trim_start_matches('/');
    let labels = &v["Config"]["Labels"];
    let matches = |k: &str, want: &str| match k {
        "name" => name.contains(
            want.trim_start_matches('/')
                .trim_start_matches('^')
                .trim_end_matches('$'),
        ),
        "id" => v["Id"].as_str().is_some_and(|i| i.starts_with(want)),
        "status" => v["State"]["Status"] == want,
        "ancestor" => v["Config"]["Image"]
            .as_str()
            .is_some_and(|i| i == want || i.starts_with(&format!("{want}:")) || v["Image"] == want),
        "network" => !v["NetworkSettings"]["Networks"][want].is_null(),
        "health" => v["State"]["Health"]["Status"] == want,
        "exited" => {
            v["State"]["Status"] == "exited" && v["State"]["ExitCode"].as_i64() == want.parse().ok()
        }
        "label" => match want.split_once('=') {
            Some((key, value)) => labels[key] == value,
            None => !labels[want].is_null(),
        },
        _ => true,
    };
    let mut keys: Vec<&str> = filters.iter().map(|(k, _)| k.as_str()).collect();
    keys.dedup();
    keys.into_iter().all(|k| {
        let mut values = filters.iter().filter(|(x, _)| x == k).map(|(_, v)| v);
        if k == "label" {
            values.all(|w| matches(k, w))
        } else {
            values.any(|w| matches(k, w))
        }
    })
}

fn list(req: &Request) -> Value {
    let filters = req.filters();
    let all = req.flag("all")
        || req.param("limit").is_some()
        || filters.iter().any(|(k, _)| k == "status" || k == "exited");
    let mut out: Vec<(i64, Value)> = Vec::new();
    for name in c::names() {
        if !all && c::running(&name).is_none() {
            continue;
        }
        let Ok(v) = inspect(&name) else {
            continue;
        };
        if !passes(&v, &filters) {
            continue;
        }
        let created: i64 = c::read(&name)
            .get("created")
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        let mut ports = Vec::new();
        for (key, bindings) in v["NetworkSettings"]["Ports"]
            .as_object()
            .into_iter()
            .flatten()
        {
            let (port, proto) = key.split_once('/').unwrap_or((key, "tcp"));
            let private: u16 = port.parse().unwrap_or(0);
            match bindings.as_array() {
                Some(l) => ports.extend(l.iter().map(|b| {
                    json!({"IP": b["HostIp"], "PrivatePort": private, "Type": proto,
                        "PublicPort": b["HostPort"].as_str().and_then(|p| p.parse::<u16>().ok())})
                })),
                None => ports.push(json!({"PrivatePort": private, "Type": proto})),
            }
        }
        let state = v["State"]["Status"].clone();
        out.push((
            created,
            json!({
                "Id": v["Id"],
                "Names": [v["Name"]],
                "Image": v["Config"]["Image"],
                "ImageID": v["Image"],
                "Command": c::read(&name).get("command").cloned().unwrap_or_default(),
                "Created": created,
                "Ports": ports,
                "Labels": v["Config"]["Labels"],
                "State": state,
                "Status": c::status_text(&name),
                "HostConfig": {"NetworkMode": v["HostConfig"]["NetworkMode"]},
                "NetworkSettings": {"Networks": v["NetworkSettings"]["Networks"]},
                "Mounts": v["Mounts"],
            }),
        ));
    }
    out.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    let limit = req
        .param("limit")
        .and_then(|l| l.parse::<usize>().ok())
        .filter(|&l| l > 0)
        .unwrap_or(usize::MAX);
    Value::Array(out.into_iter().take(limit).map(|(_, v)| v).collect())
}

// ---- output --------------------------------------------------------------------------------

fn tty_of(name: &str) -> bool {
    engine::service_doc(name)["tty"].as_bool().unwrap_or(false)
}

/// A file that keeps growing, read from where the last reading stopped. The open handle
/// survives the removal of a `--rm` container.
struct Tail {
    path: std::path::PathBuf,
    file: Option<File>,
    pos: u64,
}

impl Tail {
    fn new(path: std::path::PathBuf, pos: u64) -> Tail {
        Tail {
            path,
            file: None,
            pos,
        }
    }

    fn read(&mut self) -> Vec<u8> {
        if self.file.is_none() {
            self.file = File::open(&self.path).ok();
        }
        let mut data = Vec::new();
        if let Some(f) = self.file.as_mut() {
            // Rotation truncates the file.
            if f.metadata().is_ok_and(|m| m.len() < self.pos) {
                self.pos = 0;
            }
            if f.seek(SeekFrom::Start(self.pos)).is_ok() && f.read_to_end(&mut data).is_ok() {
                self.pos += data.len() as u64;
            }
        }
        data
    }
}

fn logs(req: &Request, name: &str, s: &Stream) -> Reply {
    if c::unreadable(&c::read(name)) {
        return Err(Failure(
            400,
            "configured logging driver does not support reading".into(),
        ));
    }
    let tty = tty_of(name);
    let wanted = req.flag("stdout") || (tty && req.flag("stderr"));
    let stamps = req.flag("timestamps");
    let seconds = |k: &str| {
        req.param(k)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|&v| v > 0.0)
    };
    let (since, until) = (seconds("since"), seconds("until"));
    let mut offset = match req.param("tail").and_then(|t| t.parse::<usize>().ok()) {
        Some(n) => c::log_tail(name, n),
        None => 0,
    };
    let kind = if tty {
        "application/vnd.docker.raw-stream"
    } else {
        "application/vnd.docker.multiplexed-stream"
    };
    let out = Chunked::start(s, kind)?;
    let gone = req.flag("follow").then(|| watch(s));
    loop {
        let alive = c::running(name).is_some() && !gone.as_ref().is_some_and(|g| g.load(SeqCst));
        let mut piece = Vec::new();
        for (at, text) in c::log_after(name, &mut offset) {
            let t = at.map(|n| n as f64 / 1e9);
            if !wanted
                || since.is_some_and(|s| t.is_some_and(|t| t < s))
                || until.is_some_and(|u| t.is_some_and(|t| t > u))
            {
                continue;
            }
            let stamp = if stamps {
                format!("{} ", engine::rfc3339_nanos(at.unwrap_or(0)))
            } else {
                String::new()
            };
            let end = if tty { "\r\n" } else { "\n" };
            piece.extend(http::frame(
                tty,
                1,
                format!("{stamp}{text}{end}").as_bytes(),
            ));
        }
        out.send(&piece)?;
        if !req.flag("follow") || !alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(out.end()?)
}

/// Sends what the container prints from now (or from the start, with `logs`) until it ends.
fn follow(run: &Started, name: &str, s: &Stream, tail: &mut Tail, tty: bool, gone: &AtomicBool) {
    let before = c::read(name).get("finished").cloned();
    let mut seen = false;
    loop {
        let running = c::running(name).is_some();
        seen |= running;
        let over = run.exit().is_some()
            || (!running
                && !run.launched.load(SeqCst)
                && (seen || c::read(name).get("finished").cloned() != before))
            || !c::exists(name) && !run.launched.load(SeqCst);
        let data = tail.read();
        if !data.is_empty() && s.send(&http::frame(tty, 1, &data)).is_err() {
            return;
        }
        if over && data.is_empty() || gone.load(SeqCst) {
            return;
        }
        if data.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn attach(state: &State, req: &Request, conn: &mut Connection, s: &Stream, name: &str) -> Reply {
    let tty = tty_of(name);
    let run = current(state, name);
    let path = c::log_path(name);
    let start = if req.flag("logs") {
        0
    } else {
        std::fs::metadata(&path).map_or(0, |m| m.len())
    };
    let mut tail = Tail::new(path, start);
    let output = req.flag("stdout") || req.flag("stderr");
    let input = req.flag("stdin") && c::spec(name).contains_key("stdin");
    http::upgrade(s, req, tty)?;
    if !req.flag("stream") {
        if output {
            s.send(&http::frame(tty, 1, &tail.read()))?;
        }
        return Ok(());
    }
    let gone = Arc::new(AtomicBool::new(false));
    if !input {
        follow(&run, name, s, &mut tail, tty, &gone);
        return Ok(());
    }
    let typed = run.input.lock().expect("in").clone();
    let printer = {
        let (run, name, s, gone) = (run.clone(), name.to_string(), s.clone(), gone.clone());
        std::thread::spawn(move || {
            if output {
                follow(&run, &name, &s, &mut tail, tty, &gone);
            } else {
                exit_code(&run, &name, "next-exit");
            }
            // Also ends the reading below.
            s.finish();
        })
    };
    let mut buf = vec![0u8; 16 << 10];
    loop {
        match conn.input.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Some(t) = &typed {
                    let _ = t.send(buf[..n].to_vec());
                }
            }
        }
    }
    if let Some(t) = &typed {
        let _ = t.send(Vec::new());
    }
    let _ = printer.join();
    gone.store(true, SeqCst);
    Ok(())
}

// ---- top, stats, changes, files ------------------------------------------------------------

fn top(req: &Request, name: &str, s: &Stream) -> Reply {
    let mut args = vec!["top".to_string(), name.to_string()];
    if let Some(a) = req.param("ps_args").filter(|a| !a.is_empty()) {
        args.extend(a.split_whitespace().map(str::to_string));
    }
    let text = run(&args)?;
    let mut lines = text.lines();
    let titles: Vec<&str> = lines.next().unwrap_or("").split_whitespace().collect();
    let processes: Vec<Vec<String>> = lines
        .map(|l| {
            // The last column is the command, with its spaces.
            let mut rest = l.trim_start();
            let mut row = Vec::new();
            for _ in 1..titles.len() {
                let (word, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                row.push(word.to_string());
                rest = tail.trim_start();
            }
            row.push(rest.to_string());
            row
        })
        .collect();
    Ok(http::respond_json(
        s,
        200,
        &json!({"Titles": titles, "Processes": processes}),
    )?)
}

struct Sample {
    cpu_nanos: u64,
    wall_nanos: u64,
    memory: u64,
    tasks: u64,
    at: u64,
}

fn sample(name: &str) -> Sample {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as u64;
    match c::running(name) {
        Some(pid) => {
            let pids: Vec<u32> = crate::procs::container(pid).iter().map(|p| p.pid).collect();
            Sample {
                cpu_nanos: crate::procs::cpu_time(pid) * 100,
                wall_nanos: at.saturating_mul(cpus),
                memory: crate::oom::used(&pids) as u64,
                tasks: crate::tree::tasks_of(pid),
                at,
            }
        }
        None => Sample {
            cpu_nanos: 0,
            wall_nanos: 0,
            memory: 0,
            tasks: 0,
            at,
        },
    }
}

fn stats(req: &Request, name: &str, s: &Stream) -> Reply {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    let id = c::read(name).get("id").cloned().unwrap_or_default();
    let cpu = |x: &Sample| {
        json!({
            "cpu_usage": {"total_usage": x.cpu_nanos, "usage_in_kernelmode": 0, "usage_in_usermode": x.cpu_nanos},
            "system_cpu_usage": x.wall_nanos,
            "online_cpus": cpus,
        })
    };
    let report = |x: &Sample, before: &Sample| {
        json!({
            "name": format!("/{name}"),
            "id": id,
            "read": engine::rfc3339_nanos(x.at),
            "preread": engine::rfc3339_nanos(before.at),
            "cpu_stats": cpu(x),
            "precpu_stats": cpu(before),
            "memory_stats": {"usage": x.memory, "limit": engine::memory_limit(name), "stats": {}},
            "pids_stats": {"current": x.tasks},
            "blkio_stats": {},
            "networks": {},
        })
    };
    let stream = req.param("stream").is_none() || req.flag("stream");
    let mut before = sample(name);
    if !stream {
        if !req.flag("one-shot") {
            std::thread::sleep(Duration::from_millis(500));
        }
        let now = sample(name);
        return Ok(http::respond_json(s, 200, &report(&now, &before))?);
    }
    let out = Chunked::start(s, "application/json")?;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let now = sample(name);
        out.json(&report(&now, &before))?;
        before = now;
        if c::running(name).is_none() {
            break;
        }
    }
    Ok(out.end()?)
}

fn changes(name: &str, s: &Stream) -> Reply {
    let list: Vec<Value> = run(&["diff", name])?
        .lines()
        .filter_map(|l| {
            let (kind, path) = l.split_once(' ')?;
            let kind = match kind {
                "C" => 0,
                "A" => 1,
                _ => 2,
            };
            Some(json!({"Path": path, "Kind": kind}))
        })
        .collect();
    Ok(http::respond_json(s, 200, &Value::Array(list))?)
}

/// The `X-Docker-Container-Path-Stat` header, from the first entry of the archive.
fn path_stat(archive: &[u8]) -> Option<String> {
    let mut tar = tar::Archive::new(archive);
    let entry = tar.entries().ok()?.next()?.ok()?;
    let header = entry.header();
    let name = entry
        .path()
        .ok()?
        .to_string_lossy()
        .trim_end_matches('/')
        .to_string();
    let mut mode = u64::from(header.mode().ok()?);
    // Go's file mode bits.
    if header.entry_type().is_dir() {
        mode |= 1 << 31;
    } else if header.entry_type().is_symlink() {
        mode |= 1 << 27;
    }
    let link = entry
        .link_name()
        .ok()
        .flatten()
        .map_or_else(String::new, |l| l.to_string_lossy().into_owned());
    let stat = json!({
        "name": name,
        "size": header.size().unwrap_or(0),
        "mode": mode,
        "mtime": engine::iso8601(header.mtime().unwrap_or(0)),
        "linkTarget": link,
    });
    Some(crate::registry::base64(stat.to_string().as_bytes()))
}

fn archive_out(req: &Request, name: &str, s: &Stream) -> Reply {
    let path = req
        .param("path")
        .ok_or_else(|| Failure(400, "no path".into()))?;
    let out = command(&["cp", &format!("{name}:{path}"), "-"]).output()?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        return Err(match Failure::from(text) {
            Failure(500, m) if m.contains("No such file") => Failure(404, m),
            f => f,
        });
    }
    let stat = path_stat(&out.stdout)
        .map(|v| format!("X-Docker-Container-Path-Stat: {v}\r\n"))
        .unwrap_or_default();
    let body: &[u8] = if req.method == "HEAD" {
        b""
    } else {
        &out.stdout
    };
    Ok(http::respond(s, 200, "application/x-tar", &stat, body)?)
}

fn archive_in(req: &Request, conn: &mut Connection, name: &str, s: &Stream) -> Reply {
    let path = req
        .param("path")
        .ok_or_else(|| Failure(400, "no path".into()))?;
    let mut child = command(&["cp", "-", &format!("{name}:{path}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut body = conn.body(req);
    if let Some(mut pipe) = child.stdin.take() {
        // The command may refuse before reading everything: the rest is still taken in.
        if std::io::copy(&mut body, &mut pipe).is_err() {
            let _ = std::io::copy(&mut body, &mut std::io::sink());
        }
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
    }
    done(s, 200)
}

// ---- exec ----------------------------------------------------------------------------------

#[derive(Default)]
struct Progress {
    running: bool,
    exit: Option<i32>,
    /// Where `resize` writes while it runs.
    size: Option<std::path::PathBuf>,
}

pub struct Exec {
    id: String,
    container: String,
    cmd: Vec<String>,
    env: Vec<String>,
    workdir: String,
    user: String,
    tty: bool,
    stdin: bool,
    output: bool,
    progress: Mutex<Progress>,
}

fn exec_create(
    state: &State,
    req: &Request,
    conn: &mut Connection,
    s: &Stream,
    name: &str,
) -> Reply {
    let body = json_body(conn, req)?;
    let Some(pid) = c::running(name) else {
        return Err(Failure(409, format!("container {name} is not running")));
    };
    if crate::status::get(pid, "paused").is_some() {
        return Err(Failure(409, engine::exec_paused(name)));
    }
    let cmd = strings(&body["Cmd"]);
    if cmd.is_empty() {
        return Err(Failure(400, "No exec command specified".into()));
    }
    let id = crate::resources::random_id(name);
    let text = |k: &str| body[k].as_str().unwrap_or("").to_string();
    let exec = Exec {
        id: id.clone(),
        container: name.to_string(),
        cmd,
        env: strings(&body["Env"]),
        workdir: text("WorkingDir"),
        user: text("User"),
        tty: body["Tty"].as_bool().unwrap_or(false),
        stdin: body["AttachStdin"].as_bool().unwrap_or(false),
        output: body["AttachStdout"].as_bool().unwrap_or(false)
            || body["AttachStderr"].as_bool().unwrap_or(false),
        progress: Mutex::default(),
    };
    state
        .execs
        .lock()
        .expect("execs")
        .insert(id.clone(), Arc::new(exec));
    engine::announce(Some(name), "exec_create");
    Ok(http::respond_json(s, 201, &json!({"Id": id}))?)
}

pub fn exec_route(
    state: &State,
    req: &Request,
    conn: &mut Connection,
    s: &Stream,
    id: &str,
    what: &str,
) -> Reply {
    let exec = state
        .execs
        .lock()
        .expect("execs")
        .get(id)
        .cloned()
        .ok_or_else(|| Failure(404, format!("No such exec instance: {id}")))?;
    match what {
        "start" => exec_start(req, conn, s, &exec),
        "resize" => {
            let (h, w) = (req.param("h").unwrap_or("0"), req.param("w").unwrap_or("0"));
            if let Some(path) = &exec.progress.lock().expect("exec").size {
                std::fs::write(path, format!("{h} {w}"))?;
            }
            done(s, 200)
        }
        "json" => {
            let p = exec.progress.lock().expect("exec");
            let v = json!({
                "ID": exec.id,
                "ContainerID": c::read(&exec.container).get("id").cloned().unwrap_or_default(),
                "Running": p.running,
                "ExitCode": p.exit,
                "OpenStdin": exec.stdin,
                "Pid": 0,
                "ProcessConfig": {
                    "tty": exec.tty,
                    "entrypoint": exec.cmd[0],
                    "arguments": &exec.cmd[1..],
                    "user": exec.user,
                },
            });
            Ok(http::respond_json(s, 200, &v)?)
        }
        _ => Err(Failure(404, "page not found".into())),
    }
}

fn exec_start(req: &Request, conn: &mut Connection, s: &Stream, exec: &Arc<Exec>) -> Reply {
    let body = json_body(conn, req)?;
    let detach = body["Detach"].as_bool().unwrap_or(false);
    let request = json!({
        "kind": "exec",
        "argv": exec.cmd,
        "env": exec.env,
        "workdir": exec.workdir,
        "user": exec.user,
        "stdin": exec.stdin && !detach,
        "tty": exec.tty && !detach,
        "detach": detach,
    });
    let pending = engine::ask(&exec.container, request, exec.stdin.then_some(&[][..]))?;
    engine::announce(Some(&exec.container), "exec_start");
    if detach {
        return done(s, 200);
    }
    {
        let mut p = exec.progress.lock().expect("exec");
        p.running = true;
        p.size = exec.tty.then(|| pending.path("size"));
    }
    http::upgrade(s, req, exec.tty)?;
    let over = Arc::new(AtomicBool::new(false));
    let printer = {
        let (s, over, exec) = (s.clone(), over.clone(), exec.clone());
        let base = pending.path("in");
        let (mut out, mut err) = (
            Tail::new(pending.path("out"), 0),
            Tail::new(pending.path("err"), 0),
        );
        let code_file = pending.path("exit");
        let pid = pending.pid();
        std::thread::spawn(move || {
            let code = loop {
                // Read before the output, so that nothing written before the end is missed.
                let code = std::fs::read_to_string(&code_file)
                    .ok()
                    .and_then(|t| t.trim().parse::<i32>().ok());
                let alive = c::running(&exec.container) == Some(pid);
                let mut quiet = true;
                for (stream, tail) in [(1, &mut out), (2, &mut err)] {
                    let mut data = tail.read();
                    if data.is_empty() {
                        continue;
                    }
                    quiet = false;
                    if exec.tty {
                        data = crate::tty::output_bytes(&base, &data);
                    }
                    if exec.output && s.send(&http::frame(exec.tty, stream, &data)).is_err() {
                        break;
                    }
                }
                if let Some(code) = code {
                    break code;
                }
                if !alive {
                    break 137;
                }
                if quiet {
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            {
                let mut p = exec.progress.lock().expect("exec");
                p.running = false;
                p.exit = Some(code);
                p.size = None;
            }
            engine::announce_with(
                Some(&exec.container),
                "exec_die",
                &[("exitCode", &code.to_string())],
            );
            over.store(true, SeqCst);
            // Also ends the reading below.
            s.finish();
        })
    };
    if exec.stdin {
        let mut terminal = exec
            .tty
            .then(|| engine::Terminal::open(&pending.path("in")))
            .flatten();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(pending.path("in"))
            .ok();
        let mut buf = vec![0u8; 16 << 10];
        loop {
            let n = conn.input.read(&mut buf).unwrap_or(0);
            if over.load(SeqCst) {
                break;
            }
            let ended = match (terminal.as_mut(), file.as_mut()) {
                (Some(t), _) => {
                    let (echo, ended) = t.feed(&buf[..n]);
                    if !echo.is_empty() {
                        let _ = Writer(s.clone()).write_all(&echo);
                    }
                    ended
                }
                (None, Some(f)) => n == 0 || f.write_all(&buf[..n]).is_err(),
                (None, None) => true,
            };
            if ended {
                let _ = std::fs::write(pending.path("ineof"), b"");
                break;
            }
        }
    }
    let _ = printer.join();
    pending.clean();
    Ok(())
}

/// Execs of containers that are gone are forgotten.
pub fn forget(execs: &mut HashMap<String, Arc<Exec>>, container: &str) {
    execs.retain(|_, e| e.container != container);
}
