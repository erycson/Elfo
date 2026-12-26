//! `/containers/*` and `/exec/*`.

use super::http::{self, Chunked, Connection, Request};
use super::net::Stream;
use super::{Failure, Reply, State, command, json_body, run, strings, watch};
use crate::containers as c;
use crate::{engine, images};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::channel;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A run of a container as the server follows it: who attached to it before it started and how it
/// ended (a `--rm` container leaves no record behind).
pub struct Started {
    /// Where the run will be found by those who attach before it starts, and how many they are.
    pipe: String,
    waiting: Mutex<usize>,
    launched: AtomicBool,
    exit: Mutex<Option<i32>>,
    ended: Condvar,
}

impl Started {
    fn new() -> Arc<Started> {
        Arc::new(Started {
            pipe: crate::attach::pipe_name(),
            waiting: Mutex::new(0),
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
                return Err(Failure(
                    409,
                    format!("cannot kill container: {id}: container {name} is not running"),
                ));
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
            if let Some(pid) = c::running(&name).filter(|_| !req.flag("force")) {
                return Err(Failure(409, engine::removal_refused(&name, pid)));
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
        ("POST", [id, "attach"]) => attach(state, req, conn, s, &find(id)?, false),
        ("GET", [id, "attach", "ws"]) => attach(state, req, conn, s, &find(id)?, true),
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

/// A container in the network of another has no endpoint of its own to name or to address.
fn shared_network_endpoints(body: &Value) -> Result<(), Failure> {
    let mode = body["HostConfig"]["NetworkMode"].as_str().unwrap_or("");
    if crate::netns::target_of(mode).is_none() {
        return Ok(());
    }
    let endpoints = body["NetworkingConfig"]["EndpointsConfig"].as_object();
    for e in endpoints.into_iter().flat_map(Map::values) {
        if !strings(&e["Aliases"]).is_empty() {
            return Err(Failure(
                400,
                "network-scoped alias is supported only for containers in user defined networks"
                    .into(),
            ));
        }
        let address = |k: &str| e["IPAMConfig"][k].as_str().is_some_and(|s| !s.is_empty());
        if address("IPv4Address") || address("IPv6Address") {
            return Err(Failure(
                400,
                "user specified IP address is supported on user defined networks only".into(),
            ));
        }
    }
    Ok(())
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
    let host = &body["HostConfig"];
    let policy = host["RestartPolicy"]["Name"].as_str().unwrap_or("");
    if host["AutoRemove"].as_bool() == Some(true) && crate::cli::restarts(policy) {
        let refused = "can't create 'AutoRemove' container with restart policy";
        return Err(Failure(400, refused.into()));
    }
    // Creating does not download: the client pulls and asks again.
    images::resolve(image).map_err(|_| Failure(404, format!("No such image: {image}")))?;
    shared_network_endpoints(&body)?;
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
        let once = body["StdinOnce"].as_bool() == Some(true);
        c::set_spec(&name, "stdin_once", if once { "1" } else { "0" });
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

/// Starts it as `start` does, with those who attached already, and watches how it ends.
fn launch(state: &State, name: &str) -> Result<(), Failure> {
    let run = {
        let mut all = state.containers.lock().expect("containers");
        let entry = all.entry(name.to_string()).or_insert_with(Started::new);
        // Not the run before, whose end may not have been seen yet.
        if entry.launched.load(SeqCst) {
            *entry = Started::new();
        }
        entry.clone()
    };
    let started = {
        let waiting = run.waiting.lock().expect("waiting");
        run.launched.store(true, SeqCst);
        let awaited = crate::attach::await_these(&run.pipe, *waiting, (0, 0));
        drop(waiting);
        c::start_awaited(name, true, Some(&awaited))
    };
    let mut child = started.inspect_err(|_| run.launched.store(false, SeqCst))?;
    std::thread::spawn(move || {
        let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(137);
        *run.exit.lock().expect("exit") = Some(code);
        run.ended.notify_all();
    });
    Ok(())
}

fn start(state: &State, name: &str, s: &Stream) -> Reply {
    if let Some(id) = c::running(name) {
        if crate::status::paused(id) {
            return Err(Failure(409, engine::START_PAUSED.into()));
        }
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
    c_config["OpenStdin"] = json!(c::takes_input(name));
    c_config["StdinOnce"] = json!(c::input_once(name));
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
    let listed = if crate::netns::target_of(&mode).is_some() {
        Vec::new()
    } else if networks.is_empty() {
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
    fn new(path: std::path::PathBuf) -> Tail {
        Tail {
            path,
            file: None,
            pos: 0,
        }
    }

    fn read(&mut self) -> Vec<u8> {
        if self.file.is_none() {
            self.file = File::open(&self.path).ok();
        }
        let mut data = Vec::new();
        if let Some(f) = self.file.as_mut()
            && f.seek(SeekFrom::Start(self.pos)).is_ok()
            && f.read_to_end(&mut data).is_ok()
        {
            self.pos += data.len() as u64;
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
    let (stdout, stderr) = (req.flag("stdout"), req.flag("stderr"));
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
        for l in c::log_after(name, &mut offset) {
            let t = l.at.map(|n| n as f64 / 1e9);
            let wanted = match (tty, l.stderr) {
                (true, _) => stdout || stderr,
                (false, true) => stderr,
                (false, false) => stdout,
            };
            if !wanted
                || since.is_some_and(|s| t.is_some_and(|t| t < s))
                || until.is_some_and(|u| t.is_some_and(|t| t > u))
            {
                continue;
            }
            let stamp = if stamps {
                format!("{} ", engine::rfc3339_nanos(l.at.unwrap_or(0)))
            } else {
                String::new()
            };
            let text = format!("{stamp}{}\n", l.text);
            piece.extend(http::frame(tty, 1 + u8::from(l.stderr), text.as_bytes()));
        }
        out.send(&piece)?;
        if !req.flag("follow") || !alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(out.end()?)
}

/// What an attachment gets of the log.
struct Shown {
    log: c::LogTail,
    /// The streams are not told apart: with a terminal, and over a websocket.
    raw: bool,
    stdout: bool,
    stderr: bool,
}

impl Shown {
    /// Sends what is new, each stream as its own. How much it was.
    fn send(&mut self, to: &Stream) -> std::io::Result<usize> {
        let mut sent = 0;
        for (stderr, data) in self.log.read(u64::MAX) {
            sent += data.len();
            if if stderr { self.stderr } else { self.stdout } {
                to.send(&http::frame(self.raw, 1 + u8::from(stderr), &data))?;
            }
        }
        Ok(sent)
    }

    /// Sends all that the container writes until it ends.
    fn follow(&mut self, run: &Started, name: &str, to: &Stream, gone: &AtomicBool) {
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
            // Read first: the log is whole by then.
            let last = gone.load(SeqCst);
            let Ok(sent) = self.send(to) else { return };
            if over && sent == 0 || last {
                return;
            }
            if sent == 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

/// The keys that detach from a terminal, as the request has them.
fn detach_keys(keys: &str) -> Result<crate::attach::Escape, Failure> {
    crate::attach::detach_keys(keys)
        .map(crate::attach::Escape::new)
        .map_err(|_| Failure(400, format!("Invalid detach keys ({keys}) provided")))
}

/// Attaches to the run, or to the next one if the container does not run. `None`: there is none.
fn join(
    run: &Started,
    name: &str,
    wants: crate::attach::Wants,
) -> Option<crate::attach::Attachment> {
    loop {
        // Read first: a run that ended has no pipe any more.
        let over = run.exit().is_some();
        let field = c::running(name).and_then(|p| crate::status::get(p, crate::attach::FIELD));
        let launched = run.launched.load(SeqCst);
        if let Some(pipe) = field.as_deref().or(launched.then_some(run.pipe.as_str()))
            && let Ok(a) = crate::attach::Attachment::connect(pipe, wants)
        {
            return Some(a);
        }
        if over || !launched && !c::exists(name) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(if launched { 1 } else { 5 }));
    }
}

/// `attach`, and with `web` the same over a websocket, where the streams are not told apart.
fn attach(
    state: &State,
    req: &Request,
    conn: &mut Connection,
    s: &Stream,
    name: &str,
    web: bool,
) -> Reply {
    let mut escape = detach_keys(req.param("detachKeys").unwrap_or(""))?;
    if let Some(pid) = c::running(name) {
        if crate::status::paused(pid) {
            return Err(Failure(409, engine::attach_paused(name)));
        }
        if crate::status::get(pid, "died").is_some() {
            return Err(Failure(
                409,
                format!("container {name} is restarting, wait until the container is running"),
            ));
        }
    }
    let tty = tty_of(name);
    // Before 1.42 a websocket had all of the streams, whatever the request said.
    let all = web && req.version.is_some_and(|v| v < (1, 42));
    let logs = req.flag("logs");
    let wants = crate::attach::Wants {
        stdin: (all || req.flag("stdin")) && c::takes_input(name),
        stdout: all || req.flag("stdout"),
        stderr: all || req.flag("stderr"),
    };
    let output = wants.stdout || wants.stderr;
    let run = current(state, name);
    let mut shown = Shown {
        log: c::LogTail::new(name, false),
        raw: tty || web,
        stdout: wants.stdout,
        stderr: wants.stderr,
    };
    if !web {
        http::upgrade(s, req, tty)?;
    }
    let to = if web {
        http::websocket(s, req)?
    } else {
        s.clone()
    };
    let raw = tty || web;
    if !req.flag("stream") {
        if logs {
            shown.send(&to)?;
        }
        return Ok(());
    }
    if c::running(name).is_none() {
        // The start waits for it, so that it misses nothing.
        let mut waiting = run.waiting.lock().expect("waiting");
        if !run.launched.load(SeqCst) {
            *waiting += 1;
        }
    }
    let (found, attached) = channel();
    let printer = {
        let (name, to) = (name.to_string(), to.clone());
        std::thread::spawn(move || {
            let mut wants = wants;
            if logs && output {
                // What was written before and what comes next, in one piece: the log has both.
                (wants.stdout, wants.stderr) = (false, false);
            }
            if let Some(a) = join(&run, &name, wants) {
                engine::announce(Some(&name), "attach");
                let _ = found.send(a.clone());
                if logs && output {
                    let gone = AtomicBool::new(false);
                    std::thread::scope(|t| {
                        t.spawn(|| {
                            a.follow(|_, _| true);
                            gone.store(true, SeqCst);
                        });
                        shown.follow(&run, &name, &to, &gone);
                        a.leave();
                    });
                } else {
                    a.follow(|stream, data| to.send(&http::frame(raw, stream, data)).is_ok());
                    a.leave();
                }
            }
            // Also ends the reading below.
            to.finish();
        })
    };
    if wants.stdin
        && let Ok(a) = attached.recv()
    {
        let mut web = web.then(http::Messages::default);
        let mut buf = vec![0u8; 16 << 10];
        loop {
            let n = match &mut web {
                Some(m) => m.read(&mut conn.input, s, &mut buf),
                None => conn.input.read(&mut buf),
            };
            let Ok(n @ 1..) = n else {
                a.end_input();
                // Docker's daemon ends the output too when that leaves the container's input open.
                if tty || !c::input_once(name) {
                    a.leave();
                }
                break;
            };
            if !tty {
                a.type_in(&buf[..n]);
                continue;
            }
            let (typed, detach) = escape.pass(&buf[..n]);
            a.type_in(&typed);
            if detach {
                a.leave();
                engine::announce(Some(name), "detach");
                break;
            }
        }
    }
    let _ = printer.join();
    Ok(())
}

// ---- top, stats, changes, files ------------------------------------------------------------

fn top(req: &Request, name: &str, s: &Stream) -> Reply {
    if c::running(name).is_none() {
        return Err(Failure(409, format!("container {name} is not running")));
    }
    let options = req.param("ps_args").unwrap_or("");
    let table = engine::processes(name, options).map_err(|e| Failure(500, e))?;
    engine::announce(Some(name), "top");
    Ok(http::respond_json(
        s,
        200,
        &json!({"Titles": table.titles, "Processes": table.rows}),
    )?)
}

struct Sample {
    cpu_nanos: u64,
    wall_nanos: u64,
    memory: u64,
    /// `None` if this version of Elfo cannot count them.
    tasks: Option<u64>,
    at: u64,
}

fn sample(name: &str) -> Sample {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as u64;
    match c::running(name) {
        Some(pid) => {
            let pids = crate::procs::container(pid);
            Sample {
                cpu_nanos: crate::procs::cpu_time(pid) * 100,
                wall_nanos: at.saturating_mul(cpus),
                memory: crate::oom::used(&pids) as u64,
                tasks: crate::status::tasks(pid),
                at,
            }
        }
        None => Sample {
            cpu_nanos: 0,
            wall_nanos: 0,
            memory: 0,
            tasks: None,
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
            "pids_stats": x.tasks.map_or(json!({}), |n| json!({"current": n})),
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
    detach_keys: String,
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
    if crate::status::paused(pid) {
        return Err(Failure(409, engine::exec_paused(name)));
    }
    let cmd = strings(&body["Cmd"]);
    if cmd.is_empty() {
        return Err(Failure(400, "No exec command specified".into()));
    }
    detach_keys(body["DetachKeys"].as_str().unwrap_or(""))?;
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
        detach_keys: text("DetachKeys"),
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
        "tty": exec.tty,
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
    let mut escape = detach_keys(&exec.detach_keys)?;
    let (typed, ended) = (pending.path("in"), pending.path("ineof"));
    let over = Arc::new(AtomicBool::new(false));
    // The client detached: the command goes on, and how it ends is still recorded.
    let left = Arc::new(AtomicBool::new(false));
    let printer = {
        let (s, over, left, exec) = (s.clone(), over.clone(), left.clone(), exec.clone());
        let (mut out, mut err) = (
            Tail::new(pending.path("out")),
            Tail::new(pending.path("err")),
        );
        let code_file = pending.path("exit");
        let pid = pending.pid();
        std::thread::spawn(move || {
            let code = loop {
                // Before the code: a container gone by then has left all the codes it had.
                let alive = c::running(&exec.container) == Some(pid);
                // Read before the output, so that nothing written before the end is missed.
                let code = std::fs::read_to_string(&code_file)
                    .ok()
                    .and_then(|t| t.trim().parse::<i32>().ok());
                let mut quiet = true;
                for (stream, tail) in [(1, &mut out), (2, &mut err)] {
                    let data = tail.read();
                    if data.is_empty() {
                        continue;
                    }
                    quiet = false;
                    if exec.output
                        && !left.load(SeqCst)
                        && s.send(&http::frame(exec.tty, stream, &data)).is_err()
                    {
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
            pending.clean();
            // Also ends the reading below.
            if !left.load(SeqCst) {
                s.finish();
            }
        })
    };
    if exec.stdin {
        let mut file = std::fs::OpenOptions::new().append(true).open(typed).ok();
        let mut buf = vec![0u8; 16 << 10];
        loop {
            let n = conn.input.read(&mut buf).unwrap_or(0);
            if over.load(SeqCst) {
                break;
            }
            let (keys, detach) = if exec.tty {
                escape.pass(&buf[..n])
            } else {
                (buf[..n].to_vec(), false)
            };
            if n == 0 || file.as_mut().is_none_or(|f| f.write_all(&keys).is_err()) {
                let _ = std::fs::write(&ended, b"");
                break;
            }
            if detach {
                left.store(true, SeqCst);
                engine::announce(Some(&exec.container), "exec_detach");
                return Ok(());
            }
        }
    }
    let _ = printer.join();
    Ok(())
}

/// Execs of containers that are gone are forgotten.
pub fn forget(execs: &mut HashMap<String, Arc<Exec>>, container: &str) {
    execs.retain(|_, e| e.container != container);
}
