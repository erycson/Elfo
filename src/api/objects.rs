//! Everything but containers: system, images, build, volumes, networks and events.

use super::http::{self, Chunked, Connection, Request};
use super::net::Stream;
use super::{Failure, Reply, command, json_body, run, run_lines, strings, watch};
use crate::{engine, images, resources, store};
use serde_json::{Map, Value, json};
use std::process::Stdio;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};

pub fn route(req: &Request, conn: &mut Connection, s: &Stream, parts: &[&str]) -> Reply {
    let method = req.method.as_str();
    match (method, parts) {
        ("GET", ["version"]) => Ok(http::respond_json(s, 200, &version())?),
        ("GET", ["info"]) => Ok(http::respond_json(s, 200, &info())?),
        ("GET", ["system", "df"]) => disk_usage(s),
        ("POST", ["auth"]) => auth(req, conn, s),
        ("GET", ["events"]) => events(req, s),
        ("POST", ["build"]) => build(req, conn, s),
        ("POST", ["build", "prune"]) => {
            let mut idle = std::time::Duration::ZERO;
            let mut filters = Vec::new();
            for (k, v) in req.filters() {
                match k.as_str() {
                    "until" | "unused-for" => idle = crate::health::duration(&v)?,
                    _ => filters.push(format!("{k}=={v}")),
                }
            }
            let keep = ["keep-storage", "reserved-space", "max-used-space"]
                .iter()
                .filter_map(|k| req.param(k)?.parse::<u64>().ok())
                .max()
                .unwrap_or(0);
            let before = crate::build_cache::entries();
            let (_, bytes) = crate::build_cache::prune_matching(idle, keep, &filters);
            let gone: Vec<String> = before
                .iter()
                .filter(|e| !e.0.exists())
                .filter_map(|e| Some(e.0.file_stem()?.to_string_lossy().into_owned()))
                .collect();
            Ok(http::respond_json(
                s,
                200,
                &json!({"CachesDeleted": gone, "SpaceReclaimed": bytes}),
            )?)
        }
        ("POST", ["commit"]) => commit(req, s),
        (_, ["images", rest @ ..]) => image_route(req, conn, s, rest),
        (_, ["volumes", rest @ ..]) => volume_route(req, conn, s, rest),
        (_, ["networks", rest @ ..]) => network_route(req, conn, s, rest),
        _ => Err(Failure(404, "page not found".into())),
    }
}

fn version() -> Value {
    let v = env!("CARGO_PKG_VERSION");
    json!({
        "Platform": {"Name": "Elfo"},
        "Components": [{"Name": "Engine", "Version": v, "Details": {"ApiVersion": http::API_VERSION}}],
        "Version": v,
        "ApiVersion": http::API_VERSION,
        "MinAPIVersion": "1.24",
        "GitCommit": "",
        "GoVersion": "",
        "Os": "linux",
        "Arch": "amd64",
        "KernelVersion": crate::sys::KERNEL_RELEASE,
    })
}

fn info() -> Value {
    let mut v = resources::info_json();
    let names = crate::containers::names();
    let running = names
        .iter()
        .filter(|n| crate::containers::running(n).is_some())
        .count();
    for (key, value) in [
        ("ID", json!("elfo")),
        (
            "SystemTime",
            json!(engine::rfc3339_nanos(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos() as u64)
            )),
        ),
        ("Name", json!("elfo")),
        ("Containers", json!(names.len())),
        ("ContainersRunning", json!(running)),
        ("ContainersPaused", json!(0)),
        ("ContainersStopped", json!(names.len() - running)),
        ("Images", json!(images::rows().len())),
        ("OSType", json!("linux")),
        ("Architecture", json!("x86_64")),
        ("OperatingSystem", json!("Elfo")),
        ("ServerVersion", json!(env!("CARGO_PKG_VERSION"))),
        ("DockerRootDir", json!(store::home().to_string_lossy())),
        ("CDISpecDirs", json!(crate::cdi::spec_dirs())),
        (
            "DiscoveredDevices",
            json!(
                crate::cdi::devices()
                    .into_iter()
                    .map(|d| json!({"Source": "cdi", "ID": d.name}))
                    .collect::<Vec<_>>()
            ),
        ),
        ("Driver", json!("elfo-ram")),
    ] {
        v[key] = value;
    }
    v
}

/// The build cache as `docker system df` lists it.
fn build_cache() -> Vec<Value> {
    crate::build_cache::entries()
        .iter()
        .map(|(path, size, used)| {
            let used = used
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let used = crate::engine::iso8601(used);
            json!({
                "ID": path.file_stem().unwrap_or_default().to_string_lossy(),
                "Type": "regular",
                "Description": "layer of a build step",
                "InUse": false,
                "Shared": false,
                "Size": size,
                "CreatedAt": used,
                "LastUsedAt": used,
                "UsageCount": 1,
            })
        })
        .collect()
}

fn disk_usage(s: &Stream) -> Reply {
    let images: Vec<Value> = image_list(&[]);
    let layers: u64 = images.iter().filter_map(|i| i["Size"].as_u64()).sum();
    let containers: Vec<Value> = crate::containers::names()
        .iter()
        .filter_map(|n| super::containers::inspect(n).ok())
        .collect();
    let volumes = volume_list()?;
    Ok(http::respond_json(
        s,
        200,
        &json!({
            "LayersSize": layers,
            "Images": images,
            "Containers": containers,
            "Volumes": volumes,
            "BuildCache": build_cache(),
        }),
    )?)
}

/// `{"username","password","serveraddress"}` from a base64 `X-Registry-Auth` header or a body.
fn registry_login(req: &Request) -> Option<String> {
    let header = req.header("x-registry-auth")?;
    let plain = crate::registry::unbase64(&header.replace('-', "+").replace('_', "/"))?;
    let v: Value = serde_json::from_slice(&plain).ok()?;
    let user = v["username"].as_str().filter(|u| !u.is_empty())?;
    Some(format!("{user}:{}", v["password"].as_str().unwrap_or("")))
}

fn auth(req: &Request, conn: &mut Connection, s: &Stream) -> Reply {
    let body = json_body(conn, req)?;
    let text = |k: &str| body[k].as_str().unwrap_or("").to_string();
    let server = match text("serveraddress") {
        a if a.is_empty() => String::new(),
        a => a,
    };
    let mut args = vec![
        "login".to_string(),
        "-u".into(),
        text("username"),
        "--password-stdin".into(),
    ];
    if !server.is_empty() {
        args.push(server);
    }
    let mut child = command(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut pipe) = child.stdin.take() {
        std::io::Write::write_all(&mut pipe, text("password").as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(Failure(
            401,
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(http::respond_json(
        s,
        200,
        &json!({"Status": "Login Succeeded"}),
    )?)
}

// ---- events --------------------------------------------------------------------------------

fn events(req: &Request, s: &Stream) -> Reply {
    let mut args: Vec<String> = ["events", "--format", "{{json .}}"]
        .map(String::from)
        .to_vec();
    for key in ["since", "until"] {
        if let Some(v) = req.param(key) {
            args.push(format!("--{key}={v}"));
        }
    }
    for (k, v) in req.filters() {
        args.push(format!("--filter={k}={v}"));
    }
    let out = Chunked::start(s, "application/json")?;
    let mut child = command(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()?;
    let lines = child.stdout.take().map(std::io::BufReader::new);
    let child = Arc::new(Mutex::new(child));
    // Without an end it runs until the client leaves, events or not.
    if req.param("until").is_none() {
        let (gone, child) = (watch(s), Arc::downgrade(&child));
        std::thread::spawn(move || {
            while !gone.load(SeqCst) && child.strong_count() > 0 {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            if let Some(child) = child.upgrade() {
                let _ = child.lock().expect("events").kill();
            }
        });
    }
    for line in lines.into_iter().flat_map(std::io::BufRead::lines) {
        let Ok(line) = line else { break };
        if out.send(format!("{line}\n").as_bytes()).is_err() {
            break;
        }
    }
    let mut child = child.lock().expect("events");
    let _ = child.kill();
    let _ = child.wait();
    Ok(out.end()?)
}

// ---- images --------------------------------------------------------------------------------

fn image_summary(name: &str) -> Option<Value> {
    let v = images::inspect_json(name).ok()?;
    Some(json!({
        "Id": v["Id"],
        "ParentId": "",
        "RepoTags": v["RepoTags"],
        "RepoDigests": v["RepoDigests"],
        "Created": created_seconds(name),
        "Size": v["Size"],
        "SharedSize": -1,
        "VirtualSize": v["Size"],
        "Labels": v["Config"]["Labels"],
        "Containers": -1,
    }))
}

fn created_seconds(name: &str) -> i64 {
    let created = images::meta(name).map(|m| m.created).unwrap_or_default();
    images::parse_time(&created).unwrap_or(0) as i64
}

fn image_list(filters: &[(String, String)]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for name in store::list().unwrap_or_default() {
        let Some(image) = image_summary(&name) else {
            continue;
        };
        let keeps = filters.iter().all(|(k, want)| match k.as_str() {
            "reference" => image["RepoTags"].as_array().is_some_and(|tags| {
                tags.iter().filter_map(Value::as_str).any(|t| {
                    let repo = t.rsplit_once(':').map_or(t, |(r, _)| r);
                    store::find_image(want) == store::find_image(&name)
                        || want == t
                        || want == repo
                        || want.strip_suffix('*').is_some_and(|p| t.starts_with(p))
                })
            }),
            "label" => match want.split_once('=') {
                Some((key, value)) => image["Labels"][key] == value,
                None => !image["Labels"][want.as_str()].is_null(),
            },
            "dangling" => {
                let none = image["RepoTags"].as_array().is_none_or(Vec::is_empty);
                none == matches!(want.as_str(), "true" | "1")
            }
            _ => true,
        });
        if !keeps {
            continue;
        }
        // Two names of one image are one entry with two tags.
        match out.iter_mut().find(|o| o["Id"] == image["Id"]) {
            Some(same) => {
                let more = image["RepoTags"].as_array().cloned().unwrap_or_default();
                if let Some(tags) = same["RepoTags"].as_array_mut() {
                    for t in more {
                        if !tags.contains(&t) {
                            tags.push(t);
                        }
                    }
                }
            }
            None => out.push(image),
        }
    }
    out
}

/// The image a request names: by reference or by (a prefix of) its id.
fn find_image(name: &str) -> Result<String, Failure> {
    let missing = || Failure(404, format!("No such image: {name}"));
    if images::resolve(name).is_ok() {
        return Ok(name.to_string());
    }
    let id = name.strip_prefix("sha256:").unwrap_or(name);
    if id.len() < 6 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(missing());
    }
    store::list()
        .unwrap_or_default()
        .into_iter()
        .find(|n| {
            images::inspect_json(n).is_ok_and(|v| {
                v["Id"]
                    .as_str()
                    .is_some_and(|i| i.trim_start_matches("sha256:").starts_with(id))
            })
        })
        .ok_or_else(missing)
}

/// Streams what a command prints as progress messages; its failure ends the stream with an error.
fn progress(s: &Stream, args: &[String], auth: Option<String>, key: &str) -> Reply {
    let out = Chunked::start(s, "application/json")?;
    let mut cmd = command(args);
    if let Some(a) = auth {
        cmd.env("ELFO_REGISTRY_AUTH", a);
    }
    let result = run_lines(cmd, |line| {
        let text = if key == "stream" {
            format!("{line}\n")
        } else {
            line.to_string()
        };
        out.json(&json!({ key: text }))
    });
    if let Err(Failure(_, message)) = result {
        out.json(&json!({"errorDetail": {"message": message}, "error": message}))?;
    }
    Ok(out.end()?)
}

/// What `rmi` and `image prune` said they removed, as the API lists it.
fn removed(said: &str) -> Vec<Value> {
    said.lines()
        .filter_map(|l| {
            let (what, value) = l.split_once(": ")?;
            matches!(what, "Untagged" | "Deleted").then(|| json!({what: value}))
        })
        .collect()
}

fn image_route(req: &Request, conn: &mut Connection, s: &Stream, rest: &[&str]) -> Reply {
    let method = req.method.as_str();
    // Names may hold slashes: the action is the last part.
    let split = |rest: &[&str]| {
        let (last, name) = rest.split_last()?;
        Some((name.join("/"), (*last).to_string()))
    };
    match (method, rest) {
        ("GET", ["json"]) => Ok(http::respond_json(
            s,
            200,
            &Value::Array(image_list(&req.filters())),
        )?),
        ("POST", ["create"]) => {
            if req.param("fromSrc").is_some_and(|v| !v.is_empty()) {
                return import(req, conn, s);
            }
            let from = req
                .param("fromImage")
                .ok_or_else(|| Failure(400, "no image".into()))?;
            let name = match req.param("tag").filter(|t| !t.is_empty()) {
                Some(t) if t.starts_with("sha256:") => format!("{from}@{t}"),
                Some(t) => format!("{from}:{t}"),
                None => from.to_string(),
            };
            let mut args = vec!["pull".to_string()];
            if let Some(p) = req.param("platform").filter(|p| !p.is_empty()) {
                args.push(format!("--platform={p}"));
            }
            args.push(name);
            progress(s, &args, registry_login(req), "status")
        }
        ("POST", ["load"]) => {
            let mut child = command(&["load"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            if let Some(mut pipe) = child.stdin.take() {
                let mut body = conn.body(req);
                if std::io::copy(&mut body, &mut pipe).is_err() {
                    let _ = std::io::copy(&mut body, &mut std::io::sink());
                }
            }
            let out = child.wait_with_output()?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
            }
            let stream = Chunked::start(s, "application/json")?;
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                stream.json(&json!({"stream": format!("{line}\n")}))?;
            }
            Ok(stream.end()?)
        }
        ("GET", ["get"]) => save(s, &req.params("names").collect::<Vec<_>>()),
        ("POST", ["prune"]) => {
            let all = req
                .filters()
                .iter()
                .any(|(k, v)| k == "dangling" && v == "false");
            let mut args = vec!["image", "prune", "-f"];
            if all {
                args.push("-a");
            }
            let sizes = || -> std::collections::HashMap<String, u64> {
                let size = |n: String| images::meta(&n).ok().map(|m| (m.id, m.size));
                let names = store::list().unwrap_or_default();
                names.into_iter().filter_map(size).collect()
            };
            let before = sizes();
            let deleted = removed(&run(&args)?);
            let after = sizes();
            let freed: u64 = before
                .iter()
                .filter(|(id, _)| !after.contains_key(*id))
                .map(|(_, size)| size)
                .sum();
            Ok(http::respond_json(
                s,
                200,
                &json!({"ImagesDeleted": deleted, "SpaceReclaimed": freed}),
            )?)
        }
        ("DELETE", _) => {
            let name = find_image(&rest.join("/"))?;
            let mut args = vec!["rmi"];
            if req.flag("force") {
                args.push("-f");
            }
            args.push(&name);
            let done = removed(&run(&args)?);
            Ok(http::respond_json(s, 200, &Value::Array(done))?)
        }
        _ => {
            let (name, action) =
                split(rest).ok_or_else(|| Failure(404, "page not found".into()))?;
            // `push` names the repository and sends the tag apart.
            let tagged = match req.param("tag").filter(|t| !t.is_empty()) {
                Some(t) if action == "push" => format!("{name}:{t}"),
                _ => name,
            };
            let name = find_image(&tagged)?;
            match (method, action.as_str()) {
                ("GET", "json") => {
                    let v = images::inspect_json(&name)?;
                    Ok(http::respond_json(s, 200, &v)?)
                }
                ("GET", "history") => history(s, &name),
                ("GET", "get") => save(s, &[&name]),
                ("POST", "push") => {
                    progress(s, &["push".into(), name], registry_login(req), "status")
                }
                ("POST", "tag") => {
                    let repo = req
                        .param("repo")
                        .ok_or_else(|| Failure(400, "no repository".into()))?;
                    let new = match req.param("tag").filter(|t| !t.is_empty()) {
                        Some(t) => format!("{repo}:{t}"),
                        None => repo.to_string(),
                    };
                    run(&["tag", &name, &new])?;
                    Ok(http::respond(s, 201, "text/plain", "", b"")?)
                }
                _ => Err(Failure(404, "page not found".into())),
            }
        }
    }
}

fn history(s: &Stream, name: &str) -> Reply {
    let text = run(&[
        "history",
        "--no-trunc",
        "--human=false",
        "--format",
        "{{json .}}",
        name,
    ])?;
    let created = created_seconds(name);
    let rows: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|r| {
            json!({
                "Id": r["ID"],
                "Created": created,
                "CreatedBy": r["CreatedBy"],
                "Tags": Value::Null,
                "Size": r["Size"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0),
                "Comment": r["Comment"],
            })
        })
        .collect();
    Ok(http::respond_json(s, 200, &Value::Array(rows))?)
}

fn save(s: &Stream, names: &[&str]) -> Reply {
    let mut args = vec!["save".to_string()];
    for n in names {
        args.push(find_image(n)?);
    }
    let out = command(&args).output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
    }
    Ok(http::respond(s, 200, "application/x-tar", "", &out.stdout)?)
}

fn import(req: &Request, conn: &mut Connection, s: &Stream) -> Reply {
    let mut args = vec!["import".to_string()];
    for change in req.params("changes") {
        args.push(format!("--change={change}"));
    }
    args.push("-".into());
    if let Some(repo) = req.param("repo").filter(|r| !r.is_empty()) {
        match req.param("tag").filter(|t| !t.is_empty()) {
            Some(t) => args.push(format!("{repo}:{t}")),
            None => args.push(repo.to_string()),
        }
    }
    let mut child = command(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut pipe) = child.stdin.take() {
        let mut body = conn.body(req);
        if std::io::copy(&mut body, &mut pipe).is_err() {
            let _ = std::io::copy(&mut body, &mut std::io::sink());
        }
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
    }
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(http::respond_json(s, 200, &json!({"status": id}))?)
}

fn commit(req: &Request, s: &Stream) -> Reply {
    let container = req
        .param("container")
        .ok_or_else(|| Failure(400, "no container".into()))?;
    let mut args = vec!["commit".to_string()];
    if let Some(a) = req.param("author") {
        args.push(format!("--author={a}"));
    }
    if let Some(m) = req.param("comment") {
        args.push(format!("--message={m}"));
    }
    for change in req.params("changes") {
        args.push(format!("--change={change}"));
    }
    args.push(container.to_string());
    if let Some(repo) = req.param("repo").filter(|r| !r.is_empty()) {
        match req.param("tag").filter(|t| !t.is_empty()) {
            Some(t) => args.push(format!("{repo}:{t}")),
            None => args.push(repo.to_string()),
        }
    }
    let id = run(&args)?.trim().to_string();
    Ok(http::respond_json(s, 201, &json!({"Id": id}))?)
}

// ---- build ---------------------------------------------------------------------------------

/// The classic builder: the request body is the context as a tar.
fn build(req: &Request, conn: &mut Connection, s: &Stream) -> Reply {
    if req.param("remote").is_some_and(|r| !r.is_empty()) {
        return Err(Failure(400, "remote contexts are not served".into()));
    }
    let dir = store::home().join("tmp");
    std::fs::create_dir_all(&dir)?;
    let context = dir.join(format!("context-{}.tar", resources::random_id("build")));
    let received = std::fs::File::create(&context)
        .and_then(|mut f| std::io::copy(&mut conn.body(req), &mut f));
    let answer = received
        .map_err(Failure::from)
        .and_then(|_| build_from(req, s, &context));
    let _ = std::fs::remove_file(&context);
    answer
}

fn build_from(req: &Request, s: &Stream, context: &std::path::Path) -> Reply {
    let mut args = vec!["build".to_string()];
    if let Some(f) = req.param("dockerfile").filter(|f| !f.is_empty()) {
        args.push(format!("--file={f}"));
    }
    for t in req.params("t") {
        args.push(format!("--tag={t}"));
    }
    for (param, flag) in [("buildargs", "--build-arg"), ("labels", "--label")] {
        let map: Value = req
            .param(param)
            .and_then(|t| serde_json::from_str(t).ok())
            .unwrap_or_default();
        for (k, v) in map.as_object().into_iter().flatten() {
            match v.as_str() {
                Some(v) => args.push(format!("{flag}={k}={v}")),
                None => args.push(format!("{flag}={k}")),
            }
        }
    }
    let list = |param: &str| -> Value {
        req.param(param)
            .and_then(|t| serde_json::from_str(t).ok())
            .unwrap_or_default()
    };
    for c in strings(&list("cachefrom")) {
        args.push(format!("--cache-from={c}"));
    }
    for (param, flag) in [("nocache", "--no-cache"), ("pull", "--pull")] {
        if req.flag(param) {
            args.push(flag.into());
        }
    }
    for (param, flag) in [
        ("networkmode", "--network"),
        ("platform", "--platform"),
        ("target", "--target"),
        ("shmsize", "--shm-size"),
        ("extrahosts", "--add-host"),
    ] {
        for v in req.params(param) {
            if !v.is_empty() && v != "0" && v != "default" {
                args.push(format!("{flag}={v}"));
            }
        }
    }
    args.push(context.to_string_lossy().into_owned());
    let out = Chunked::start(s, "application/json")?;
    let mut last = String::new();
    let result = run_lines(command(&args), |line| {
        last = line.to_string();
        out.json(&json!({"stream": format!("{line}\n")}))
    });
    match result {
        Ok(()) => {
            let named = req.params("t").next().map(str::to_string);
            let id = images::inspect_json(named.as_deref().unwrap_or(last.trim()))
                .ok()
                .and_then(|v| v["Id"].as_str().map(str::to_string))
                .unwrap_or_else(|| last.trim().to_string());
            out.json(&json!({"aux": {"ID": id}}))?;
        }
        Err(Failure(_, message)) => {
            out.json(&json!({"errorDetail": {"message": message}, "error": message}))?;
        }
    }
    Ok(out.end()?)
}

// ---- volumes and networks ------------------------------------------------------------------

/// `elfo <kind> inspect` of the names that exist.
fn inspected(kind: &str, names: &[String]) -> Result<Vec<Value>, Failure> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec![kind.to_string(), "inspect".into()];
    args.extend(names.iter().cloned());
    Ok(serde_json::from_str(&run(&args)?).unwrap_or_default())
}

fn all_of(kind: &str) -> Result<Vec<Value>, Failure> {
    let names: Vec<String> = run(&[kind, "ls", "-q"])?
        .lines()
        .map(str::to_string)
        .collect();
    inspected(kind, &names)
}

fn volume_list() -> Result<Vec<Value>, Failure> {
    all_of("volume")
}

/// The list filters `name`, `id`, `driver` and `label`.
fn keeps(v: &Value, filters: &[(String, String)]) -> bool {
    let mut wanted_names = filters.iter().filter(|(k, _)| k == "name").peekable();
    let name_ok = wanted_names.peek().is_none()
        || wanted_names.any(|(_, w)| v["Name"].as_str().is_some_and(|n| n.contains(w.as_str())));
    let mut wanted_ids = filters.iter().filter(|(k, _)| k == "id").peekable();
    let id_ok = wanted_ids.peek().is_none()
        || wanted_ids.any(|(_, w)| v["Id"].as_str().is_some_and(|n| n.starts_with(w.as_str())));
    name_ok
        && id_ok
        && filters.iter().all(|(k, want)| match k.as_str() {
            "label" => match want.split_once('=') {
                Some((key, value)) => v["Labels"][key] == value,
                None => !v["Labels"][want.as_str()].is_null(),
            },
            "driver" => v["Driver"] == want.as_str(),
            _ => true,
        })
}

/// `--label` and `--opt` flags from the maps of a create request.
fn map_flags(args: &mut Vec<String>, map: &Value, flag: &str) {
    for (k, v) in map.as_object().into_iter().flat_map(Map::iter) {
        args.push(format!("{flag}={k}={}", v.as_str().unwrap_or("")));
    }
}

fn volume_route(req: &Request, conn: &mut Connection, s: &Stream, rest: &[&str]) -> Reply {
    match (req.method.as_str(), rest) {
        ("GET", []) => {
            let filters = req.filters();
            let list: Vec<Value> = volume_list()?
                .into_iter()
                .filter(|v| keeps(v, &filters))
                .collect();
            Ok(http::respond_json(
                s,
                200,
                &json!({"Volumes": list, "Warnings": []}),
            )?)
        }
        ("POST", ["create"]) => {
            let body = json_body(conn, req)?;
            let mut args = vec!["volume".to_string(), "create".into()];
            if let Some(d) = body["Driver"].as_str().filter(|d| !d.is_empty()) {
                args.push(format!("--driver={d}"));
            }
            map_flags(&mut args, &body["Labels"], "--label");
            map_flags(&mut args, &body["DriverOpts"], "--opt");
            if let Some(n) = body["Name"].as_str().filter(|n| !n.is_empty()) {
                args.push(n.to_string());
            }
            let name = run(&args)?.trim().to_string();
            let v = inspected("volume", &[name])?.pop().unwrap_or_default();
            Ok(http::respond_json(s, 201, &v)?)
        }
        ("POST", ["prune"]) => {
            let mut args = vec!["volume", "prune", "-f"];
            if req
                .filters()
                .iter()
                .any(|(k, v)| k == "all" && v != "false")
            {
                args.push("-a");
            }
            run(&args)?;
            Ok(http::respond_json(
                s,
                200,
                &json!({"VolumesDeleted": [], "SpaceReclaimed": 0}),
            )?)
        }
        ("GET", [name]) => {
            let v = inspected("volume", &[(*name).to_string()])?
                .pop()
                .ok_or_else(|| Failure(404, format!("get {name}: no such volume")))?;
            Ok(http::respond_json(s, 200, &v)?)
        }
        ("DELETE", [name]) => {
            let mut args = vec!["volume", "rm"];
            if req.flag("force") {
                args.push("-f");
            }
            args.push(name);
            run(&args)?;
            Ok(http::respond(s, 204, "text/plain", "", b"")?)
        }
        _ => Err(Failure(404, "page not found".into())),
    }
}

fn network_route(req: &Request, conn: &mut Connection, s: &Stream, rest: &[&str]) -> Reply {
    let one = |name: &str| -> Result<Value, Failure> {
        inspected("network", &[name.to_string()])
            .ok()
            .and_then(|mut l| l.pop())
            .or_else(|| {
                all_of("network").ok()?.into_iter().find(|n| {
                    n["Id"].as_str().is_some_and(|i| i.starts_with(name)) && name.len() >= 6
                })
            })
            .ok_or_else(|| Failure(404, format!("network {name} not found")))
    };
    let name_of = |id: &str| -> Result<String, Failure> {
        Ok(one(id)?["Name"].as_str().unwrap_or(id).to_string())
    };
    match (req.method.as_str(), rest) {
        ("GET", []) => {
            let filters = req.filters();
            let list: Vec<Value> = all_of("network")?
                .into_iter()
                .filter(|v| keeps(v, &filters))
                .collect();
            Ok(http::respond_json(s, 200, &Value::Array(list))?)
        }
        ("POST", ["create"]) => {
            let body = json_body(conn, req)?;
            let name = body["Name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .ok_or_else(|| Failure(400, "network name is required".into()))?;
            let mut args = vec!["network".to_string(), "create".into()];
            if let Some(d) = body["Driver"].as_str().filter(|d| !d.is_empty()) {
                args.push(format!("--driver={d}"));
            }
            for (key, flag) in [
                ("Internal", "--internal"),
                ("EnableIPv6", "--ipv6"),
                ("Attachable", "--attachable"),
            ] {
                if body[key].as_bool() == Some(true) {
                    args.push(flag.into());
                }
            }
            for c in body["IPAM"]["Config"].as_array().into_iter().flatten() {
                for (key, flag) in [
                    ("Subnet", "--subnet"),
                    ("Gateway", "--gateway"),
                    ("IPRange", "--ip-range"),
                ] {
                    if let Some(v) = c[key].as_str().filter(|v| !v.is_empty()) {
                        args.push(format!("{flag}={v}"));
                    }
                }
            }
            map_flags(&mut args, &body["Labels"], "--label");
            map_flags(&mut args, &body["Options"], "--opt");
            args.push(name.to_string());
            run(&args)?;
            let id = one(name)?["Id"].clone();
            Ok(http::respond_json(
                s,
                201,
                &json!({"Id": id, "Warning": ""}),
            )?)
        }
        ("POST", ["prune"]) => {
            run(&["network", "prune", "-f"])?;
            Ok(http::respond_json(s, 200, &json!({"NetworksDeleted": []}))?)
        }
        ("POST", [id, what @ ("connect" | "disconnect")]) => {
            let body = json_body(conn, req)?;
            let container = body["Container"]
                .as_str()
                .ok_or_else(|| Failure(400, "no container".into()))?;
            let container = engine::target(container)?;
            let mut args = vec!["network".to_string(), (*what).to_string()];
            let e = &body["EndpointConfig"];
            if *what == "connect" {
                for a in strings(&e["Aliases"]) {
                    args.push(format!("--alias={a}"));
                }
                for a in strings(&e["Links"]) {
                    args.push(format!("--link={a}"));
                }
                if let Some(ip) = e["IPAMConfig"]["IPv4Address"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                {
                    args.push(format!("--ip={ip}"));
                }
            }
            args.push(name_of(id)?);
            args.push(container);
            run(&args)?;
            Ok(http::respond(s, 200, "text/plain", "", b"")?)
        }
        ("GET", [id]) => Ok(http::respond_json(s, 200, &one(id)?)?),
        ("DELETE", [id]) => {
            run(&["network", "rm", &name_of(id)?])?;
            Ok(http::respond(s, 204, "text/plain", "", b"")?)
        }
        _ => Err(Failure(404, "page not found".into())),
    }
}
