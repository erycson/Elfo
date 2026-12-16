//! `--cache-to` / `--cache-from` of the object stores (`s3`, `azblob`, `gha`), against a small
//! store that runs in the test.

mod common;
use common::{describe, fixture};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Objects = Arc<Mutex<HashMap<String, Vec<u8>>>>;

fn reply(s: &mut TcpStream, status: &str, body: &[u8], head: bool) {
    let out = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(out.as_bytes());
    if !head {
        let _ = s.write_all(body);
    }
}

/// The value of a text field of a small JSON object.
fn field(json: &str, name: &str) -> String {
    let after = json.split(&format!("\"{name}\":\"")).nth(1).unwrap_or("");
    after.split('"').next().unwrap_or("").to_string()
}

fn serve(mut s: TcpStream, objects: Objects, address: String) {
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
    let mut first = head.lines().next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_string();
    let path = first.next().unwrap_or("").to_string();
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
    let mut objects = objects.lock().unwrap();
    // The cache service of GitHub Actions.
    if let Some(rpc) = path.strip_prefix("/twirp/github.actions.results.api.v1.CacheService/") {
        let text = String::from_utf8_lossy(&body).to_string();
        assert_eq!(header("authorization").as_deref(), Some("Bearer runtime"));
        let key = field(&text, "key");
        let answer = match rpc {
            "GetCacheEntryDownloadURL" => {
                let prefix = text
                    .split("\"restore_keys\":[\"")
                    .nth(1)
                    .and_then(|r| r.split('"').next());
                let mut names: Vec<&String> = objects
                    .keys()
                    .filter(|k| {
                        **k == format!("/gha/{key}")
                            || prefix.is_some_and(|p| k.starts_with(&format!("/gha/{p}")))
                    })
                    .collect();
                names.sort();
                match names.last() {
                    Some(n) => {
                        format!("{{\"ok\":true,\"signed_download_url\":\"http://{address}{n}\"}}")
                    }
                    None => "{\"ok\":false}".to_string(),
                }
            }
            "CreateCacheEntry" => {
                format!("{{\"ok\":true,\"signed_upload_url\":\"http://{address}/gha/{key}\"}}")
            }
            _ => "{\"ok\":true}".to_string(),
        };
        return reply(&mut s, "200 OK", answer.as_bytes(), false);
    }
    // S3 and Azure: objects by path, signed requests.
    if !path.starts_with("/gha/") {
        let signed = header("authorization").unwrap_or_default();
        assert!(
            signed.starts_with("AWS4-HMAC-SHA256 Credential=ak/")
                || signed.starts_with("SharedKey account:"),
            "{method} {path}: {signed}"
        );
    }
    let name = path.split('?').next().unwrap_or("").to_string();
    match method.as_str() {
        "PUT" => {
            objects.insert(name, body);
            reply(&mut s, "201 Created", b"", false);
        }
        _ => match objects.get(&name) {
            Some(data) => reply(&mut s, "200 OK", data, method == "HEAD"),
            None => reply(&mut s, "404 Not Found", b"", method == "HEAD"),
        },
    }
}

fn folder(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("create folder");
    d
}

#[test]
fn the_build_cache_travels_by_object_stores() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address").to_string();
    let objects: Objects = Objects::default();
    let (stored, at) = (objects.clone(), address.clone());
    std::thread::spawn(move || {
        for c in listener.incoming().flatten() {
            let (stored, at) = (stored.clone(), at.clone());
            std::thread::spawn(move || serve(c, stored, at));
        }
    });
    let ctx = folder("ctx-stores");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nRUN [\"/bin/busybox\",\"true\"]\n",
    )
    .expect("write");
    let url = format!("http://{address}");
    let stores = [
        format!(
            "type=s3,bucket=b,endpoint_url={url},use_path_style=true,access_key_id=ak,\
             secret_access_key=sk,prefix=p/"
        ),
        format!(
            "type=azblob,account_url={url}/account,account_name=account,secret_access_key=a2V5"
        ),
        format!("type=gha,url_v2={url}/,token=runtime,scope=main"),
    ];
    for (i, store) in stores.iter().enumerate() {
        let build = |home: &str, flag: &str| {
            let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
                .args(["build", "-t", "x", flag, &format!("{store},mode=max"), "."])
                .current_dir(&ctx)
                .env("ELFO_HOME", folder(&format!("home-stores-{home}-{i}")))
                .env("ELFO_CACHE_FRONTEND", "off")
                .output()
                .expect("run the loader");
            assert!(o.status.success(), "{}", describe(&o));
            String::from_utf8_lossy(&o.stderr).to_string()
        };
        let first = build("to", "--cache-to");
        assert!(!first.contains("CACHED"), "{store}: {first}");
        let second = build("from", "--cache-from");
        assert!(second.contains("CACHED"), "{store}: {second}");
    }
    let names: Vec<String> = objects.lock().unwrap().keys().cloned().collect();
    assert!(
        names.iter().any(|n| n == "/b/p/manifests/buildkit"),
        "{names:?}"
    );
    assert!(
        names
            .iter()
            .any(|n| n == "/account/buildkit-cache/manifests/buildkit"),
        "{names:?}"
    );
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("/gha/elfo-manifests-main-")),
        "{names:?}"
    );
}
