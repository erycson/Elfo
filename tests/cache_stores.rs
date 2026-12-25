//! `--cache-to` / `--cache-from` of the object stores (`s3`, `azblob`, `gha`), against a small
//! store that runs in the test.

mod common;
#[path = "common/gha.rs"]
mod gha;

use common::{InTime, describe, fixture};
use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Objects = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// S3 and Azure: objects by path, signed requests.
fn serve(mut s: TcpStream, objects: Objects, actions: Arc<Mutex<gha::Store>>) {
    let Some(r) = gha::Request::read(&mut s) else {
        return;
    };
    if gha::answer(&mut s, &r, &actions) {
        return;
    }
    let signed = r.header("authorization").unwrap_or_default();
    assert!(
        signed.starts_with("AWS4-HMAC-SHA256 Credential=ak/")
            || signed.starts_with("SharedKey account:"),
        "{} {}: {signed}",
        r.method,
        r.target
    );
    let name = r.target.split('?').next().unwrap_or("").to_string();
    let mut objects = objects.lock().unwrap();
    match r.method.as_str() {
        "PUT" => {
            objects.insert(name, r.body);
            gha::reply(&mut s, "201 Created", "", b"", false);
        }
        method => match objects.get(&name) {
            Some(data) => gha::reply(&mut s, "200 OK", "", data, method == "HEAD"),
            None => gha::reply(&mut s, "404 Not Found", "", b"", method == "HEAD"),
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
    let actions: Arc<Mutex<gha::Store>> = Arc::default();
    let (stored, service) = (objects.clone(), actions.clone());
    std::thread::spawn(move || {
        for c in listener.incoming().flatten() {
            let (stored, service) = (stored.clone(), service.clone());
            std::thread::spawn(move || serve(c, stored, service));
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
        format!("type=gha,url_v2={url}/,token={},scope=main", gha::TOKEN),
        format!("type=gha,url={url}/,token={},scope=first", gha::TOKEN),
    ];
    for (i, store) in stores.iter().enumerate() {
        let build = |home: &str, flag: &str| {
            let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
                .args(["build", "-t", "x", flag, &format!("{store},mode=max"), "."])
                .current_dir(&ctx)
                .env("ELFO_HOME", folder(&format!("home-stores-{home}-{i}")))
                .env("ELFO_CACHE_FRONTEND", "off")
                .output_in_time()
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
    let names = actions.lock().unwrap().keys();
    for manifest in ["elfo-manifests-main-", "elfo-manifests-first-"] {
        assert!(names.iter().any(|n| n.starts_with(manifest)), "{names:?}");
    }
}
