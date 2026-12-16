//! `pull`: downloads an image from a registry (Docker/OCI v2 API) through Windows' WinHTTP, which
//! already handles TLS, proxies and redirects. The result is an OCI tar in the local store.

use crate::json::quotes;
use crate::{sha256, store, tar};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Networking::WinHttp::*;

const KINDS: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub(crate) struct Response {
    pub(crate) status: u32,
    headers: String,
    pub(crate) body: Vec<u8>,
}

struct Handle(*mut core::ffi::c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle opened by WinHttp*.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

/// GET on `https://host/path` (or `http` for `localhost`), with extra headers.
fn get(url: &str, extras: &[String]) -> Result<Response, String> {
    send("GET", url, extras, &[])
}

/// Any method, with a body. Redirects and TLS are WinHTTP's.
fn send(method: &str, url: &str, extras: &[String], payload: &[u8]) -> Result<Response, String> {
    request(method, url, extras, payload, false)
}

/// One HTTP request through WinHTTP; `insecure` accepts any certificate.
pub(crate) fn request(
    method: &str,
    url: &str,
    extras: &[String],
    payload: &[u8],
    insecure: bool,
) -> Result<Response, String> {
    let (https, rest) = match url.strip_prefix("https://") {
        Some(r) => (true, r),
        None => (
            false,
            url.strip_prefix("http://").ok_or("url without scheme")?,
        ),
    };
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, "/".to_string()), |(a, c)| (a, format!("/{c}")));
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "invalid port")?),
        None => (authority, if https { 443 } else { 80 }),
    };
    // SAFETY: NUL-terminated UTF-16 strings live through the calls; the handles close on Drop.
    unsafe {
        let session = Handle(WinHttpOpen(
            wide("elfo").as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ));
        if session.0.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        let con = Handle(WinHttpConnect(session.0, wide(host).as_ptr(), port, 0));
        if con.0.is_null() {
            return Err(format!("could not connect to {host}"));
        }
        let req = Handle(WinHttpOpenRequest(
            con.0,
            wide(method).as_ptr(),
            wide(&path).as_ptr(),
            null(),
            null(),
            null(),
            if https { WINHTTP_FLAG_SECURE } else { 0 },
        ));
        if req.0.is_null() {
            return Err("WinHttpOpenRequest failed".into());
        }
        if insecure {
            use windows_sys::Win32::Networking::WinHttp as http;
            let flags: u32 = http::SECURITY_FLAG_IGNORE_UNKNOWN_CA
                | http::SECURITY_FLAG_IGNORE_CERT_CN_INVALID
                | http::SECURITY_FLAG_IGNORE_CERT_DATE_INVALID
                | http::SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE;
            http::WinHttpSetOption(
                req.0,
                http::WINHTTP_OPTION_SECURITY_FLAGS,
                (&raw const flags).cast(),
                4,
            );
        }
        for h in extras {
            let w = wide(h);
            WinHttpAddRequestHeaders(
                req.0,
                w.as_ptr(),
                u32::MAX,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            );
        }
        let (data, len) = if payload.is_empty() {
            (null(), 0)
        } else {
            (payload.as_ptr().cast(), payload.len() as u32)
        };
        if WinHttpSendRequest(req.0, null(), 0, data, len, len, 0) == 0
            || WinHttpReceiveResponse(req.0, null_mut()) == 0
        {
            return Err(format!(
                "{url}: the request failed (error {})",
                windows_sys::Win32::Foundation::GetLastError()
            ));
        }
        let mut status = 0u32;
        let mut n = 4u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut n,
            null_mut(),
        );
        let mut n = 0u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            null(),
            null_mut(),
            &mut n,
            null_mut(),
        );
        let mut buf = vec![0u16; (n as usize / 2) + 1];
        let mut n = (buf.len() * 2) as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            null(),
            buf.as_mut_ptr().cast(),
            &mut n,
            null_mut(),
        );
        let headers = String::from_utf16_lossy(&buf[..(n as usize / 2).min(buf.len())]);
        let mut body = Vec::new();
        let mut block = vec![0u8; 1 << 20];
        loop {
            let mut read = 0u32;
            if WinHttpReadData(
                req.0,
                block.as_mut_ptr().cast(),
                block.len() as u32,
                &mut read,
            ) == 0
            {
                return Err(format!("{url}: read interrupted"));
            }
            if read == 0 {
                break;
            }
            body.extend_from_slice(&block[..read as usize]);
        }
        Ok(Response {
            status,
            headers,
            body,
        })
    }
}

/// Body of a GET on any URL (`import` from a URL, `ADD`).
/// One request with its headers, for the stores of the build cache: status and body.
pub fn http(
    method: &str,
    url: &str,
    headers: &[String],
    body: &[u8],
) -> Result<(u32, Vec<u8>), String> {
    send(method, url, headers, body).map(|r| (r.status, r.body))
}

pub fn fetch(url: &str) -> Result<Vec<u8>, String> {
    Ok(download(url)?.body)
}

/// A file of a web server, with what its headers say of it.
pub struct Download {
    pub body: Vec<u8>,
    /// `Last-Modified`, as sent.
    pub modified: Option<String>,
    /// The `filename` of `Content-Disposition`.
    pub name: Option<String>,
}

pub fn download(url: &str) -> Result<Download, String> {
    let r = get(url, &[])?;
    if r.status != 200 {
        return Err(format!("{url}: HTTP {}", r.status));
    }
    let modified = header(&r, "Last-Modified").map(str::to_string);
    let name = header(&r, "Content-Disposition").and_then(|d| {
        d.split(';').find_map(|p| {
            let (k, v) = p.trim().split_once('=')?;
            k.eq_ignore_ascii_case("filename")
                .then(|| v.trim_matches('"').to_string())
        })
    });
    Ok(Download {
        body: r.body,
        modified,
        name,
    })
}

fn header<'a>(r: &'a Response, name: &str) -> Option<&'a str> {
    r.headers.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// `registry/repository:tag` (or `@digest`), with Docker Hub's defaults.
#[derive(Debug, PartialEq)]
pub struct Reference {
    pub registry: String,
    pub repo: String,
    pub tag: String,
}

pub fn reference(s: &str) -> Result<Reference, String> {
    let (body, tag) = if let Some((c, d)) = s.split_once('@') {
        (c, d.to_string())
    } else {
        let last = s.rsplit('/').next().unwrap_or(s);
        match last.rsplit_once(':') {
            Some((_, t)) => (&s[..s.len() - t.len() - 1], t.to_string()),
            None => (s, "latest".to_string()),
        }
    };
    let (first, rest) = body.split_once('/').unwrap_or(("", body));
    let is_record = !rest.is_empty() && (first.contains(['.', ':']) || first == "localhost");
    // `docker.io` and its other names are Docker Hub.
    let hub = matches!(first, "docker.io" | "index.docker.io");
    let body = if hub { rest } else { body };
    let (registry, repo) = if is_record && !hub {
        (first.to_string(), rest.to_string())
    } else if body.contains('/') {
        ("registry-1.docker.io".to_string(), body.to_string())
    } else {
        (
            "registry-1.docker.io".to_string(),
            format!("library/{body}"),
        )
    };
    if repo.is_empty() {
        return Err(format!("invalid reference: {s}"));
    }
    Ok(Reference {
        registry,
        repo,
        tag,
    })
}

struct Client {
    base: String,
    repo: String,
    token: Option<String>,
    /// `Basic` credentials for registries that ask for them directly, and for the token request.
    creds: Option<(String, String)>,
    /// Token scope: `pull` or `pull,push`.
    actions: &'static str,
    basic: bool,
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for ch in data.chunks(3) {
        let n = ch
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, &x)| a | u32::from(x) << (16 - 8 * i));
        for k in 0..4 {
            if k <= ch.len() {
                out.push(T[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn unbase64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().filter(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = acc << 6 | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits & 0xff) as u8);
        }
    }
    Some(out)
}

fn auth_file() -> std::path::PathBuf {
    store::home().join("auth.json")
}

/// The key under which a registry's credentials are kept (Docker Hub has several names).
fn auth_key(server: &str) -> String {
    let s = server
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let s = s.split('/').next().unwrap_or(s);
    match s {
        "docker.io" | "index.docker.io" | "registry-1.docker.io" | "registry.hub.docker.com" => {
            "registry-1.docker.io".to_string()
        }
        s => s.to_string(),
    }
}

/// User and password saved by `login` for a registry.
pub fn credentials(server: &str) -> Option<(String, String)> {
    // What an API client sent with its request wins.
    if let Ok(sent) = std::env::var("ELFO_REGISTRY_AUTH")
        && let Some((u, p)) = sent.split_once(':')
    {
        return Some((u.to_string(), p.to_string()));
    }
    // What the client of a build lent for the registries it reads: `host user:password` lines.
    if let Ok(lent) = std::env::var("ELFO_REGISTRY_AUTHS")
        && let Some((u, p)) = lent
            .lines()
            .filter_map(|l| l.split_once(' '))
            .find(|(h, _)| auth_key(h) == auth_key(server))
            .and_then(|(_, c)| c.split_once(':'))
    {
        return Some((u.to_string(), p.to_string()));
    }
    let j: serde_json::Value = serde_json::from_slice(&std::fs::read(auth_file()).ok()?).ok()?;
    let a = j["auths"][auth_key(server)]["auth"].as_str()?;
    let raw = String::from_utf8(unbase64(a)?).ok()?;
    let (u, p) = raw.split_once(':')?;
    Some((u.to_string(), p.to_string()))
}

fn save_auth(server: &str, creds: Option<(&str, &str)>) -> Result<(), String> {
    let mut j: serde_json::Value = std::fs::read(auth_file())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if !j["auths"].is_object() {
        j["auths"] = serde_json::json!({});
    }
    let key = auth_key(server);
    match creds {
        Some((u, p)) => {
            j["auths"][&key] = serde_json::json!({"auth": base64(format!("{u}:{p}").as_bytes())})
        }
        None => {
            j["auths"].as_object_mut().map(|o| o.remove(&key));
        }
    }
    std::fs::create_dir_all(store::home()).map_err(|e| e.to_string())?;
    std::fs::write(
        auth_file(),
        serde_json::to_string_pretty(&j).unwrap_or_default(),
    )
    .map_err(|e| format!("{}: {e}", auth_file().display()))
}

fn base_of(registry: &str) -> String {
    let local = registry.starts_with("localhost") || registry.starts_with("127.0.0.1");
    format!("{}://{registry}", if local { "http" } else { "https" })
}

impl Client {
    fn new(registry: &str, repo: &str, actions: &'static str) -> Client {
        Client {
            base: base_of(registry),
            repo: repo.to_string(),
            token: None,
            creds: credentials(registry),
            actions,
            basic: false,
        }
    }

    fn headers(&self, accept: &str) -> Vec<String> {
        let mut h = Vec::new();
        if !accept.is_empty() {
            h.push(format!("Accept: {accept}"));
        }
        if let Some(t) = &self.token {
            h.push(format!("Authorization: Bearer {t}"));
        } else if self.basic
            && let Some((u, p)) = &self.creds
        {
            h.push(format!(
                "Authorization: Basic {}",
                base64(format!("{u}:{p}").as_bytes())
            ));
        }
        h
    }

    /// Any request; answers a 401 once with the credentials the registry asks for.
    fn call(
        &mut self,
        method: &str,
        url: &str,
        accept: &str,
        ctype: &str,
        body: &[u8],
    ) -> Result<Response, String> {
        let mut tried = false;
        loop {
            let mut h = self.headers(accept);
            if !ctype.is_empty() {
                h.push(format!("Content-Type: {ctype}"));
            }
            let r = send(method, url, &h, body)?;
            if r.status == 401 && !tried {
                tried = true;
                let challenge =
                    header(&r, "www-authenticate").ok_or("401 without authentication challenge")?;
                if challenge.to_ascii_lowercase().starts_with("basic") {
                    if self.creds.is_none() {
                        return Err(format!("{url}: unauthorized: log in first"));
                    }
                    self.basic = true;
                } else {
                    self.token = Some(self.search_token(challenge)?);
                }
                continue;
            }
            return Ok(r);
        }
    }

    fn get(&mut self, path: &str, accept: &str) -> Result<Response, String> {
        let url = format!("{}/v2/{}/{path}", self.base, self.repo);
        let r = self.call("GET", &url, accept, "", &[])?;
        if r.status != 200 {
            let body = String::from_utf8_lossy(&r.body)
                .chars()
                .take(200)
                .collect::<String>();
            return Err(format!("{url}: HTTP {} {body}", r.status));
        }
        Ok(r)
    }

    fn search_token(&self, challenge: &str) -> Result<String, String> {
        let field = |n: &str| {
            let p = challenge.find(&format!("{n}=\""))? + n.len() + 2;
            Some(challenge[p..].split('"').next()?.to_string())
        };
        let realm = field("realm").ok_or("challenge without realm")?;
        let mut url = realm;
        let mut sep = '?';
        if !self.repo.is_empty() {
            url.push_str(&format!(
                "{sep}scope=repository:{}:{}",
                self.repo, self.actions
            ));
            sep = '&';
        }
        if let Some(s) = field("service") {
            url.push_str(&format!("{sep}service={s}"));
        }
        let mut h = Vec::new();
        if let Some((u, p)) = &self.creds {
            h.push(format!(
                "Authorization: Basic {}",
                base64(format!("{u}:{p}").as_bytes())
            ));
        }
        let r = get(&url, &h)?;
        if r.status != 200 {
            return Err(format!(
                "unauthorized: authentication required (token: HTTP {})",
                r.status
            ));
        }
        let j: serde_json::Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
        j["token"]
            .as_str()
            .or(j["access_token"].as_str())
            .map(str::to_string)
            .ok_or_else(|| "token response without token".to_string())
    }
}

/// `login`: checks the credentials against the registry and saves them.
pub fn login(server: &str, user: &str, pass: &str) -> Result<(), String> {
    let registry = auth_key(server);
    let mut c = Client::new(&registry, "", "pull");
    c.creds = Some((user.to_string(), pass.to_string()));
    let r = c.call("GET", &format!("{}/v2/", c.base), "", "", &[])?;
    match r.status {
        200 => save_auth(&registry, Some((user, pass))),
        401 | 403 => Err("Error response from daemon: login attempt failed: unauthorized: incorrect username or password".into()),
        s => Err(format!("{registry}: HTTP {s}")),
    }
}

/// `logout`: forgets the credentials. False if there were none.
pub fn logout(server: &str) -> Result<bool, String> {
    let had = credentials(server).is_some();
    if had {
        save_auth(server, None)?;
    }
    Ok(had)
}

/// Docker Hub search (`ELFO_HUB` replaces its address, for tests): (name, description, stars, official).
pub fn search(term: &str, limit: usize) -> Result<Vec<(String, String, u64, bool)>, String> {
    let hub = std::env::var("ELFO_HUB").unwrap_or_else(|_| "https://hub.docker.com".to_string());
    let enc: String = term
        .bytes()
        .map(|c| {
            if c.is_ascii_alphanumeric() || b"-_.~".contains(&c) {
                (c as char).to_string()
            } else {
                format!("%{c:02X}")
            }
        })
        .collect();
    let r = get(
        &format!("{hub}/v2/search/repositories/?query={enc}&page_size={limit}"),
        &[],
    )?;
    if r.status != 200 {
        return Err(format!("search: HTTP {}", r.status));
    }
    let j: serde_json::Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
    Ok(j["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            (
                x["repo_name"].as_str().unwrap_or("").to_string(),
                x["short_description"].as_str().unwrap_or("").to_string(),
                x["star_count"].as_u64().unwrap_or(0),
                x["is_official"].as_bool().unwrap_or(false),
            )
        })
        .collect())
}

/// What a push sends: the manifest (and its media type) and each blob by digest.
struct Upload {
    manifest: Vec<u8>,
    kind: String,
    blobs: Vec<(String, Vec<u8>)>,
    /// The manifests of an index that carries attestations: (digest, media type, manifest).
    children: Vec<(String, String, Vec<u8>)>,
}

/// An image index with attestations goes whole: its manifests by digest, then the index.
fn upload_index(
    raw: Vec<u8>,
    list: &[serde_json::Value],
    blob: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Result<Upload, String> {
    let (mut blobs, mut children) = (Vec::new(), Vec::new());
    for entry in list {
        let digest = entry["digest"].as_str().ok_or("manifest without digest")?;
        let manifest = blob(digest).ok_or("manifest missing in the image")?;
        let m = json(&manifest)?;
        let layers = m["layers"].as_array().into_iter().flatten();
        for d in layers.chain([&m["config"]]) {
            let d = d["digest"].as_str().ok_or("blob without digest")?;
            let data = blob(d).ok_or_else(|| format!("blob {d} missing in the image"))?;
            blobs.push((d.to_string(), data));
        }
        let kind = m["mediaType"].as_str().or(entry["mediaType"].as_str());
        children.push((
            digest.to_string(),
            kind.unwrap_or("application/vnd.oci.image.manifest.v1+json")
                .to_string(),
            manifest,
        ));
    }
    Ok(Upload {
        manifest: raw,
        kind: "application/vnd.oci.image.index.v1+json".into(),
        blobs,
        children,
    })
}

fn upload_of(bytes: &[u8]) -> Result<Upload, String> {
    let items = tar::read(bytes).map_err(|e| format!("not an image ({e})"))?;
    let files: std::collections::BTreeMap<String, Vec<u8>> = items
        .into_iter()
        .filter(|i| i.kind == tar::FILE)
        .map(|i| (i.path.trim_start_matches("./").to_string(), i.data))
        .collect();
    let blob = |d: &str| {
        files
            .get(&format!("blobs/sha256/{}", d.trim_start_matches("sha256:")))
            .cloned()
    };
    if let Some(idx) = files.get("index.json") {
        let idx = json(idx)?;
        let mut cur = idx["manifests"]
            .as_array()
            .and_then(|m| {
                m.iter()
                    .find(|x| x["platform"].is_null() || x["platform"]["architecture"] == "amd64")
                    .or(m.first())
            })
            .and_then(|m| m["digest"].as_str().map(str::to_string))
            .ok_or("index.json without manifests")?;
        loop {
            let raw = blob(&cur).ok_or("manifest missing in the image")?;
            let m = json(&raw)?;
            if let Some(list) = m["manifests"].as_array() {
                let attested = list.iter().any(|x| {
                    x["annotations"]["vnd.docker.reference.type"] == "attestation-manifest"
                });
                if attested {
                    return upload_index(raw, list, &blob);
                }
                cur = list
                    .iter()
                    .find(|x| x["platform"]["architecture"] == "amd64")
                    .or(list.first())
                    .and_then(|x| x["digest"].as_str().map(str::to_string))
                    .ok_or("empty index")?;
                continue;
            }
            let mut blobs = Vec::new();
            let mut digests = vec![
                m["config"]["digest"]
                    .as_str()
                    .ok_or("manifest without config")?
                    .to_string(),
            ];
            for l in m["layers"].as_array().into_iter().flatten() {
                digests.push(
                    l["digest"]
                        .as_str()
                        .ok_or("layer without digest")?
                        .to_string(),
                );
            }
            for d in digests {
                let data = blob(&d).ok_or_else(|| format!("blob {d} missing in the image"))?;
                blobs.push((d, data));
            }
            let kind = m["mediaType"]
                .as_str()
                .unwrap_or("application/vnd.oci.image.manifest.v1+json")
                .to_string();
            return Ok(Upload {
                manifest: raw,
                kind,
                blobs,
                children: Vec::new(),
            });
        }
    }
    // `docker save` shape: config and plain layers; layers are compressed for the registry.
    let (config, layers) = crate::image::blobs(bytes)?;
    let cdig = format!("sha256:{}", sha256::hex(&config));
    let mut blobs = vec![(cdig.clone(), config.clone())];
    let mut descs = Vec::new();
    for l in &layers {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(l).map_err(|e| e.to_string())?;
        let gz = e.finish().map_err(|e| e.to_string())?;
        let d = format!("sha256:{}", sha256::hex(&gz));
        descs.push(format!(
            "{{\"mediaType\":\"application/vnd.oci.image.layer.v1.tar+gzip\",\"digest\":\"{d}\",\"size\":{}}}",
            gz.len()
        ));
        blobs.push((d, gz));
    }
    let manifest = format!(
        "{{\"schemaVersion\":2,\"mediaType\":\"application/vnd.oci.image.manifest.v1+json\",\"config\":{{\"mediaType\":\"application/vnd.oci.image.config.v1+json\",\"digest\":\"{cdig}\",\"size\":{}}},\"layers\":[{}]}}",
        config.len(),
        descs.join(",")
    );
    Ok(Upload {
        manifest: manifest.into_bytes(),
        kind: "application/vnd.oci.image.manifest.v1+json".into(),
        blobs,
        children: Vec::new(),
    })
}

/// Absolute URL of an upload `Location` (the registry may answer a path).
fn absolute(base: &str, loc: &str) -> String {
    if loc.starts_with("http://") || loc.starts_with("https://") {
        loc.to_string()
    } else {
        format!("{base}{loc}")
    }
}

/// One repository of a registry, at the tag of a reference.
pub struct Repository {
    client: Client,
    tag: String,
}

impl Repository {
    pub fn open(name: &str, actions: &'static str) -> Result<Repository, String> {
        let r = reference(name)?;
        Ok(Repository {
            client: Client::new(&r.registry, &r.repo, actions),
            tag: r.tag,
        })
    }

    /// The linux/amd64 manifest of the tag.
    pub fn manifest(&mut self) -> Result<serde_json::Value, String> {
        let mut m = json(
            &self
                .client
                .get(&format!("manifests/{}", self.tag), KINDS)?
                .body,
        )?;
        if let Some(list) = m["manifests"].as_array() {
            let digest = list
                .iter()
                .find(|x| x["platform"]["architecture"] == "amd64")
                .and_then(|x| x["digest"].as_str())
                .ok_or("no linux/amd64 manifest")?
                .to_string();
            m = json(&self.client.get(&format!("manifests/{digest}"), KINDS)?.body)?;
        }
        Ok(m)
    }

    /// What the tag holds, as it is (an index is not followed); `None` when there is no tag.
    pub fn tagged(&mut self) -> Result<Option<Vec<u8>>, String> {
        let url = format!(
            "{}/v2/{}/manifests/{}",
            self.client.base, self.client.repo, self.tag
        );
        let r = self.client.call("GET", &url, KINDS, "", &[])?;
        match r.status {
            200 => Ok(Some(r.body)),
            404 => Ok(None),
            status => Err(format!("{url}: HTTP {status}")),
        }
    }

    pub fn blob(&mut self, digest: &str) -> Result<Vec<u8>, String> {
        let body = self.client.get(&format!("blobs/{digest}"), "*/*")?.body;
        if digest.strip_prefix("sha256:") != Some(&sha256::hex(&body)) {
            return Err(format!("blob {digest} arrived corrupted"));
        }
        Ok(body)
    }

    /// Sends a blob; `false` when the registry already had it.
    pub fn upload(&mut self, digest: &str, data: &[u8]) -> Result<bool, String> {
        let c = &mut self.client;
        let url = format!("{}/v2/{}/blobs/{digest}", c.base, c.repo);
        if c.call("HEAD", &url, "", "", &[])?.status == 200 {
            return Ok(false);
        }
        let uploads = format!("{}/v2/{}/blobs/uploads/", c.base, c.repo);
        let start = c.call("POST", &uploads, "", "", &[])?;
        if start.status != 202 {
            return Err(format!(
                "{url}: upload refused (HTTP {}: unauthorized or denied)",
                start.status
            ));
        }
        let loc = header(&start, "location").ok_or("upload without Location")?;
        let target = absolute(&c.base, loc);
        let sep = if target.contains('?') { '&' } else { '?' };
        let put = c.call(
            "PUT",
            &format!("{target}{sep}digest={digest}"),
            "",
            "application/octet-stream",
            data,
        )?;
        if put.status != 201 && put.status != 200 {
            return Err(format!("{url}: blob upload failed (HTTP {})", put.status));
        }
        Ok(true)
    }

    pub fn put_manifest(&mut self, kind: &str, manifest: &[u8]) -> Result<(), String> {
        let tag = self.tag.clone();
        self.put_at(&tag, kind, manifest)
    }

    /// Puts a manifest under a tag or its digest.
    pub fn put_at(&mut self, at: &str, kind: &str, manifest: &[u8]) -> Result<(), String> {
        let c = &mut self.client;
        let url = format!("{}/v2/{}/manifests/{at}", c.base, c.repo);
        let put = c.call("PUT", &url, "", kind, manifest)?;
        if put.status != 201 && put.status != 200 {
            let body = String::from_utf8_lossy(&put.body)
                .chars()
                .take(200)
                .collect::<String>();
            return Err(format!(
                "{url}: manifest refused (HTTP {}) {body}",
                put.status
            ));
        }
        Ok(())
    }
}

/// `push`: sends the stored image to its registry. Returns the digest of the manifest.
pub fn push(name: &str) -> Result<(String, usize), String> {
    let path = store::find_image(name)
        .ok_or_else(|| format!("An image does not exist locally with the tag: {name}"))?;
    let up = upload_of(&std::fs::read(&path).map_err(|e| e.to_string())?)?;
    let mut remote = Repository::open(name, "pull,push")?;
    for (d, data) in &up.blobs {
        let short = &d[7..19.min(d.len())];
        if remote.upload(d, data)? {
            eprintln!("{short}: Pushed");
        } else {
            eprintln!("{short}: Layer already exists");
        }
    }
    for (digest, kind, manifest) in &up.children {
        remote.put_at(digest, kind, manifest)?;
    }
    remote.put_manifest(&up.kind, &up.manifest)?;
    Ok((
        format!("sha256:{}", sha256::hex(&up.manifest)),
        up.manifest.len(),
    ))
}

/// Downloads `name` and stores it. Returns the full name written.
/// How much `pull` tells: all of Docker's lines, only the final reference (`-q`), or nothing
/// (a pull made by `build` or `compose`, which have their own output).
#[derive(Clone, Copy, PartialEq)]
pub enum Show {
    All,
    Quiet,
    Nothing,
    /// The pull `run` makes of an image it does not have: the same lines, on the error output.
    Run,
}

pub fn pull(name: &str, show: Show) -> Result<String, String> {
    let r = reference(name)?;
    let tell = |line: String| {
        if show == Show::Run {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    };
    let mut c = Client::new(&r.registry, &r.repo, "pull");
    let mut resp = c.get(&format!("manifests/{}", r.tag), KINDS)?;
    let (mut m, mut raw) = (json(&resp.body)?, resp.body.clone());
    // What the registry calls the image (the index, if there is one): the `Digest:` line.
    let top = format!("sha256:{}", sha256::hex(&resp.body));
    if matches!(show, Show::All | Show::Run) {
        tell(format!("{}: Pulling from {}", r.tag, r.repo));
    }
    // Index (multi-architecture): descends to the linux/amd64 manifest.
    if let Some(list) = m["manifests"].as_array() {
        let chosen = list
            .iter()
            .find(|x| x["platform"]["os"] == "linux" && x["platform"]["architecture"] == "amd64")
            .ok_or("the image has no linux/amd64 version")?;
        let dig = chosen["digest"]
            .as_str()
            .ok_or("manifest without digest")?
            .to_string();
        resp = c.get(&format!("manifests/{dig}"), KINDS)?;
        raw = resp.body.clone();
        m = json(&raw)?;
    }
    let low = |c: &mut Client, dig: &str| -> Result<Vec<u8>, String> {
        let b = c.get(&format!("blobs/{dig}"), "*/*")?.body;
        let expected = dig
            .strip_prefix("sha256:")
            .ok_or("digest that is not sha256")?;
        if sha256::hex(&b) != expected {
            return Err(format!("blob {dig} arrived corrupted"));
        }
        Ok(b)
    };
    let cfg_dig = m["config"]["digest"]
        .as_str()
        .ok_or("manifest without config")?
        .to_string();
    let config = low(&mut c, &cfg_dig)?;
    let mut layers = Vec::new();
    for l in m["layers"].as_array().ok_or("manifest without layers")? {
        let d = l["digest"]
            .as_str()
            .ok_or("layer without digest")?
            .to_string();
        let blob = low(&mut c, &d)?;
        if matches!(show, Show::All | Show::Run) {
            tell(format!("{}: Pull complete", &d[7..19.min(d.len())]));
        }
        layers.push((d.clone(), blob));
    }
    let full = store::name_full(name);
    let man_dig = sha256::hex(&raw);
    let kind = m["mediaType"]
        .as_str()
        .unwrap_or("application/vnd.oci.image.manifest.v1+json");
    let index = format!(
        "{{\"schemaVersion\":2,\"manifests\":[{{\"mediaType\":{},\"digest\":\"sha256:{man_dig}\",\"size\":{},\"annotations\":{{\"org.opencontainers.image.ref.name\":{}}}}}]}}",
        quotes(kind),
        raw.len(),
        quotes(&full)
    );
    let mut t = tar::Writer::default();
    let mut put = |name: String, data: &[u8]| {
        t.write(&tar::Item {
            path: name,
            kind: tar::FILE,
            mode: 0o644,
            data: data.to_vec(),
            ..tar::Item::default()
        });
    };
    put("oci-layout".into(), b"{\"imageLayoutVersion\":\"1.0.0\"}");
    put("index.json".into(), index.as_bytes());
    put(format!("blobs/sha256/{man_dig}"), &raw);
    put(
        format!("blobs/sha256/{}", cfg_dig.trim_start_matches("sha256:")),
        &config,
    );
    for (d, b) in &layers {
        put(
            format!("blobs/sha256/{}", d.trim_start_matches("sha256:")),
            b,
        );
    }
    let bytes = t.close();
    crate::image::read_bytes(&bytes)?;
    let digest_file = store::image_path(&full).with_extension("digest");
    let same = std::fs::read_to_string(&digest_file).is_ok_and(|d| d.trim() == top);
    store::keep(&full, &bytes)?;
    let _ = std::fs::write(&digest_file, &top);
    let shown = if r.registry == "registry-1.docker.io" {
        format!("docker.io/{}:{}", r.repo, r.tag)
    } else {
        format!("{}/{}:{}", r.registry, r.repo, r.tag)
    };
    if show == Show::Quiet {
        println!("{shown}");
    } else if matches!(show, Show::All | Show::Run) {
        let typed = if name.contains(':') || name.contains('@') {
            name.to_string()
        } else {
            format!("{name}:{}", r.tag)
        };
        tell(format!("Digest: {top}"));
        if same {
            tell(format!("Status: Image is up to date for {typed}"));
        } else {
            tell(format!("Status: Downloaded newer image for {typed}"));
        }
        if show == Show::All {
            println!("{shown}");
        }
    }
    Ok(full)
}

fn json(b: &[u8]) -> Result<serde_json::Value, String> {
    serde_json::from_slice(b).map_err(|e| format!("manifest: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_follow_docker() {
        for name in ["docker.io/library/alpine", "index.docker.io/alpine"] {
            let r = reference(name).unwrap();
            assert_eq!(
                (r.registry.as_str(), r.repo.as_str()),
                ("registry-1.docker.io", "library/alpine")
            );
        }
        let r = reference("alpine").unwrap();
        assert_eq!(
            (r.registry.as_str(), r.repo.as_str(), r.tag.as_str()),
            ("registry-1.docker.io", "library/alpine", "latest")
        );
        let r = reference("ghcr.io/owner/app:2").unwrap();
        assert_eq!(
            (r.registry.as_str(), r.repo.as_str(), r.tag.as_str()),
            ("ghcr.io", "owner/app", "2")
        );
        let r = reference("owner/app").unwrap();
        assert_eq!(r.registry, "registry-1.docker.io");
        let r = reference("localhost:5000/x").unwrap();
        assert_eq!(
            (r.registry.as_str(), r.repo.as_str()),
            ("localhost:5000", "x")
        );
    }
}
