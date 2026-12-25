//! A real NFS server (and KDC) in a container, and an image to mount its export with.

use super::InTime;
use crate::common::{describe, fixture};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const IMAGE: &str = "elfo-nfs-server:test";

/// The ports of the server, published on the loopback with the same numbers: NFS, mount, the lock
/// manager, the portmapper, and the KDC.
const PUBLISHED: [(u16, u16, bool); 5] = [
    (32049, 32049, true),
    (32048, 32048, true),
    (32047, 32047, true),
    (111, 111, true),
    (32088, 88, false),
];

/// The servers use the same ports: one at a time.
static ONE: Mutex<()> = Mutex::new(());

fn docker(args: &[&str]) -> Option<Output> {
    let o = Command::new("docker")
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .args(args)
        .stdin(Stdio::null())
        .output_in_time()
        .ok()?;
    o.status.success().then_some(o)
}

fn built() -> bool {
    static BUILT: OnceLock<bool> = OnceLock::new();
    *BUILT.get_or_init(|| {
        let context = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/nfs-server");
        let context = context.to_str().expect("utf8");
        docker(&["version"]).is_some() && docker(&["build", "-q", "-t", IMAGE, context]).is_some()
    })
}

pub struct Ganesha {
    name: String,
    _alone: MutexGuard<'static, ()>,
}

impl Ganesha {
    /// A server of the test's own, `None` without Docker. `extra` goes to `docker run`.
    pub fn start(name: &str, extra: &[&str]) -> Option<Ganesha> {
        let alone = ONE.lock().unwrap_or_else(|e| e.into_inner());
        if !built() {
            eprintln!("skipped: no Docker to run the NFS server in");
            return None;
        }
        let server = Ganesha {
            name: format!("elfo-nfs-{name}-{}", std::process::id()),
            _alone: alone,
        };
        // The server opens files by handle, which needs the capability and the system call.
        let mut args = vec![
            "run",
            "-d",
            "--name",
            &server.name,
            "--hostname",
            "nfs.elfo.test",
            "--cap-add",
            "DAC_READ_SEARCH",
            "--security-opt",
            "seccomp=unconfined",
            "-v",
            "/export",
        ];
        let ports: Vec<String> = PUBLISHED
            .iter()
            .flat_map(|&(outside, inside, udp)| {
                let tcp = format!("127.0.0.1:{outside}:{inside}");
                let datagrams = udp.then(|| format!("{tcp}/udp"));
                std::iter::once(tcp).chain(datagrams)
            })
            .collect();
        for port in &ports {
            args.extend(["-p", port]);
        }
        args.extend_from_slice(extra);
        args.push(IMAGE);
        if docker(&args).is_none() {
            eprintln!("skipped: the NFS server did not start (a port may be taken)");
            return None;
        }
        server.ready();
        Some(server)
    }

    fn ready(&self) {
        let start = Instant::now();
        loop {
            let log = docker(&["logs", &self.name]).expect("the server's log");
            if String::from_utf8_lossy(&log.stdout).contains("NFS SERVER INITIALIZED") {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "the server never came up: {}",
                describe(&log)
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        std::thread::sleep(Duration::from_secs(2));
    }

    pub fn restart(&self) {
        docker(&["restart", &self.name]).expect("restart the server");
    }

    /// Runs a script on the server.
    pub fn sh(&self, script: &str) -> String {
        let o = docker(&["exec", &self.name, "sh", "-c", script]).expect("run on the server");
        String::from_utf8_lossy(&o.stdout).to_string()
    }

    /// Copies a file of the server to the host.
    #[allow(dead_code)]
    pub fn fetch(&self, path: &str, to: &Path) {
        let from = format!("{}:{path}", self.name);
        docker(&["cp", &from, to.to_str().expect("utf8")]).expect("copy from the server");
    }

    /// An NFS volume of the export.
    pub fn volume(&self, home: &Path, name: &str, address: &str, options: &str) {
        let o = format!("o=addr={address},port=32049,mountport=32048,{options}");
        ok(
            home,
            &[
                "volume",
                "create",
                "--opt",
                "type=nfs",
                "--opt",
                &o,
                "--opt",
                "device=:/export",
                name,
            ],
        );
    }
}

impl Drop for Ganesha {
    fn drop(&mut self) {
        docker(&["rm", "-f", "-v", &self.name]);
    }
}

pub fn command(home: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_elfo"));
    c.args(args).env("ELFO_HOME", home).stdin(Stdio::null());
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c
}

pub fn ok(home: &Path, args: &[&str]) -> String {
    let o = command(home, args)
        .output_in_time()
        .expect("run the loader");
    assert!(o.status.success(), "{args:?}: {}", describe(&o));
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// A home with the image `bb:1`, which has busybox and `nfsmm`.
pub fn image(name: &str) -> Option<PathBuf> {
    let (busybox, nfsmm) = (fixture("alpine/busybox"), fixture("musl/nfsmm"));
    if !busybox.is_file() || !nfsmm.is_file() {
        return None;
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(busybox, ctx.join("busybox")).expect("copy");
    std::fs::copy(nfsmm, ctx.join("nfsmm")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY nfsmm /bin/nfsmm\nRUN [\"/bin/busybox\", \"--install\", \"-s\", \"/bin\"]\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    Some(home)
}
