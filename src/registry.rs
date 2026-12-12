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

struct Response {
    status: u32,
    headers: String,
    body: Vec<u8>,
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
pub fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let r = get(url, &[])?;
    if r.status != 200 {
        return Err(format!("{url}: HTTP {}", r.status));
    }
    Ok(r.body)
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
    let (registry, repo) = if is_record {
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
}

impl Client {
    fn get(&mut self, path: &str, accept: &str) -> Result<Response, String> {
        let url = format!("{}/v2/{}/{path}", self.base, self.repo);
        let mut h = vec![format!("Accept: {accept}")];
        if let Some(t) = &self.token {
            h.push(format!("Authorization: Bearer {t}"));
        }
        let r = get(&url, &h)?;
        if r.status == 401 && self.token.is_none() {
            let challenge =
                header(&r, "www-authenticate").ok_or("401 without authentication challenge")?;
            self.token = Some(self.search_token(challenge)?);
            return self.get(path, accept);
        }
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
        let mut url = format!("{realm}?scope=repository:{}:pull", self.repo);
        if let Some(s) = field("service") {
            url.push_str(&format!("&service={s}"));
        }
        let r = get(&url, &[])?;
        if r.status != 200 {
            return Err(format!("token: HTTP {}", r.status));
        }
        let j: serde_json::Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
        j["token"]
            .as_str()
            .or(j["access_token"].as_str())
            .map(str::to_string)
            .ok_or_else(|| "token response without token".to_string())
    }
}

/// Downloads `name` and stores it. Returns the full name written.
pub fn pull(name: &str) -> Result<String, String> {
    let r = reference(name)?;
    let https = !(r.registry.starts_with("localhost") || r.registry.starts_with("127.0.0.1"));
    let mut c = Client {
        base: format!("{}://{}", if https { "https" } else { "http" }, r.registry),
        repo: r.repo.clone(),
        token: None,
    };
    let mut resp = c.get(&format!("manifests/{}", r.tag), KINDS)?;
    let (mut m, mut raw) = (json(&resp.body)?, resp.body.clone());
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
        eprintln!("[loader] downloading {d}");
        layers.push((d.clone(), low(&mut c, &d)?));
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
    store::keep(&full, &bytes)?;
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
