//! Logging drivers that send the log elsewhere, checked against servers of this process, and
//! the local copy that `logs` reads.

mod common;
use common::{InTime, describe, fixture};
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

fn folder(name: &str) -> PathBuf {
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create the folder");
    p
}

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader")
}

fn ok(home: &Path, args: &[&str]) -> String {
    let o = elfo(home, args);
    assert!(o.status.success(), "{args:?}: {}", describe(&o));
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn fails(home: &Path, args: &[&str]) -> String {
    let o = elfo(home, args);
    assert!(
        !o.status.success(),
        "{args:?} should fail: {}",
        describe(&o)
    );
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn image(home: &Path, name: &str) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    let ctx = folder(&format!("ctx-{name}"));
    std::fs::copy(busybox, ctx.join("busybox")).expect("copy");
    std::fs::copy(fixture("musl/netaddr"), ctx.join("netaddr")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY netaddr /bin/netaddr\n\
         RUN [\"/bin/busybox\",\"--install\",\"-s\",\"/bin\"]\n",
    )
    .expect("write");
    ok(home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    true
}

/// `run --rm` of a shell script with the given logging flags.
fn run(home: &Path, flags: &[&str], script: &str) -> String {
    let mut all = vec!["run", "--rm"];
    all.extend_from_slice(flags);
    all.extend(["bb", "sh", "-c", script]);
    ok(home, &all)
}

fn udp() -> (UdpSocket, u16) {
    let s = UdpSocket::bind("127.0.0.1:0").expect("bind");
    s.set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let port = s.local_addr().expect("address").port();
    (s, port)
}

fn datagram(s: &UdpSocket) -> Vec<u8> {
    let mut b = vec![0u8; 65536];
    let n = s.recv(&mut b).expect("a message");
    b.truncate(n);
    b
}

/// Everything one TCP client sends.
fn stream(l: TcpListener) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let (mut c, _) = l.accept().expect("accept");
        c.set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let mut data = Vec::new();
        let _ = c.read_to_end(&mut data);
        data
    })
}

#[test]
fn syslog_and_gelf_over_udp() {
    let home = folder("home-syslog");
    if !image(&home, "syslog") {
        return;
    }
    let (server, port) = udp();
    let address = format!("syslog-address=udp://127.0.0.1:{port}");
    let flags = [
        "--name",
        "s1",
        "--log-driver",
        "syslog",
        "--log-opt",
        &address,
        "--log-opt",
        "syslog-facility=local0",
        "--log-opt",
        "syslog-format=rfc5424",
        "--log-opt",
        "tag=app/{{.Name}}",
    ];
    assert_eq!(run(&home, &flags, "echo to-syslog"), "to-syslog\n");
    let m = String::from_utf8(datagram(&server)).expect("utf8");
    // local0.info
    assert!(m.starts_with("<134>1 "), "{m}");
    assert!(m.contains(" app/s1 ") && m.ends_with(" - to-syslog"), "{m}");

    let (server, port) = udp();
    let address = format!("gelf-address=udp://127.0.0.1:{port}");
    let flags = [
        "--log-driver",
        "gelf",
        "--log-opt",
        &address,
        "--log-opt",
        "gelf-compression-type=none",
        "--log-opt",
        "env=COLOR",
        "-e",
        "COLOR=blue",
    ];
    run(&home, &flags, "echo to-gelf >&2");
    let m = String::from_utf8(datagram(&server)).expect("utf8");
    for part in [
        "\"version\":\"1.1\"",
        "\"short_message\":\"to-gelf\"",
        "\"level\":3",
        "\"_COLOR\":\"blue\"",
    ] {
        assert!(m.contains(part), "{part} not in {m}");
    }
}

#[test]
fn fluentd_and_splunk_over_tcp() {
    let home = folder("home-fluentd");
    if !image(&home, "fluentd") {
        return;
    }
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = format!(
        "fluentd-address=127.0.0.1:{}",
        l.local_addr().expect("a").port()
    );
    let got = stream(l);
    let flags = ["--log-driver", "fluentd", "--log-opt", &address];
    run(&home, &flags, "echo to-fluentd");
    let data = got.join().expect("server");
    assert_eq!(data[0], 0x93, "{data:?}");
    let text = String::from_utf8_lossy(&data);
    for part in ["container_name", "stdout", "to-fluentd"] {
        assert!(text.contains(part), "{part} not in {text}");
    }

    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!(
        "splunk-url=http://127.0.0.1:{}",
        l.local_addr().expect("a").port()
    );
    let server = std::thread::spawn(move || {
        let (mut c, _) = l.accept().expect("accept");
        let mut request = Vec::new();
        let mut block = [0u8; 4096];
        while !String::from_utf8_lossy(&request).contains("to-splunk") {
            let n = c.read(&mut block).expect("read");
            assert!(n > 0, "closed early");
            request.extend_from_slice(&block[..n]);
        }
        c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .expect("write");
        String::from_utf8_lossy(&request).to_string()
    });
    let flags = [
        "--log-driver",
        "splunk",
        "--log-opt",
        &url,
        "--log-opt",
        "splunk-token=t0k",
        "--log-opt",
        "splunk-verify-connection=false",
    ];
    run(&home, &flags, "echo to-splunk");
    let request = server.join().expect("server");
    assert!(
        request.starts_with("POST /services/collector/event/1.0 ")
            && request.contains("Authorization: Splunk t0k"),
        "{request}"
    );
    assert!(request.contains("\"line\":\"to-splunk\""), "{request}");
}

#[test]
fn logs_reads_the_cache_and_errors_are_dockers() {
    let home = folder("home-logcache");
    if !image(&home, "logcache") {
        return;
    }
    let (_server, port) = udp();
    let address = format!("syslog-address=udp://127.0.0.1:{port}");
    let start = |name: &str, extra: &[&str]| {
        let mut all = vec![
            "run",
            "--name",
            name,
            "--log-driver",
            "syslog",
            "--log-opt",
            &address,
        ];
        all.extend_from_slice(extra);
        all.extend(["bb", "sh", "-c", "echo kept"]);
        ok(&home, &all);
    };
    start("cached", &[]);
    assert_eq!(ok(&home, &["logs", "cached"]), "kept\n");
    start("bare", &["--log-opt", "cache-disabled=true"]);
    assert!(
        fails(&home, &["logs", "bare"]).contains("does not support reading"),
        "logs without a cache"
    );
    let refused = |driver: &str, opts: &[&str]| {
        let mut all = vec!["run", "--rm", "--log-driver", driver];
        all.extend_from_slice(opts);
        all.extend(["bb", "true"]);
        fails(&home, &all)
    };
    assert!(refused("journald", &[]).contains("journald is not enabled on this host"));
    assert!(refused("etwlogs", &[]).contains("plugin \"etwlogs\" not found"));
    assert!(refused("gelf", &[]).contains("gelf-address is a required parameter"));
    assert!(
        refused("syslog", &["--log-opt", "nope=1"])
            .contains("unknown log opt 'nope' for syslog log driver")
    );
    // Nothing listens there: the container does not start.
    assert!(
        refused("fluentd", &["--log-opt", "fluentd-address=127.0.0.1:1"])
            .contains("failed to initialize logging driver")
    );
}

/// A certificate for `localhost` made with OpenSSL, if there is one.
fn certificate(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    let made = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
        ])
        .args(["-subj", "/CN=localhost"])
        .args(["-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1"])
        .args(["-addext", "basicConstraints=critical,CA:FALSE"])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output_in_time();
    made.is_ok_and(|o| o.status.success())
        .then_some((cert, key))
}

#[test]
fn syslog_over_tls() {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};

    let home = folder("home-tls");
    let Some((cert, key)) = certificate(&folder("certificate")) else {
        return;
    };
    if !image(&home, "tls") {
        return;
    }
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_file(&cert).expect("certificate")],
            PrivateKeyDer::from_pem_file(&key).expect("key"),
        )
        .expect("configuration");
    let config = std::sync::Arc::new(config);
    let serve = |untrusted: bool| {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("address").port();
        let config = config.clone();
        let server = std::thread::spawn(move || {
            let (c, _) = l.accept().expect("accept");
            let session = rustls::ServerConnection::new(config).expect("session");
            let mut s = rustls::StreamOwned::new(session, c);
            let mut data = Vec::new();
            let _ = s.read_to_end(&mut data);
            assert!(untrusted || !data.is_empty());
            String::from_utf8_lossy(&data).to_string()
        });
        (format!("syslog-address=tcp+tls://127.0.0.1:{port}"), server)
    };
    let (address, server) = serve(false);
    let ca = format!("syslog-tls-ca-cert={}", cert.display());
    let flags = [
        "--log-driver",
        "syslog",
        "--log-opt",
        &address,
        "--log-opt",
        &ca,
        "--log-opt",
        "syslog-format=rfc5424",
    ];
    run(&home, &flags, "echo secret");
    let got = server.join().expect("server");
    // RFC 5425: the length, then the message.
    let (length, message) = got.split_once(' ').expect("a length");
    assert_eq!(length.parse(), Ok(message.len()), "{got}");
    assert!(message.ends_with(" - secret"), "{got}");

    // Nobody Windows trusts signed this certificate.
    let (address, server) = serve(true);
    let error = fails(
        &home,
        &[
            "run",
            "--rm",
            "--log-driver",
            "syslog",
            "--log-opt",
            &address,
            "bb",
            "true",
        ],
    );
    assert!(
        error.contains("failed to initialize logging driver"),
        "{error}"
    );
    server.join().expect("server");
}

/// Answers every request with 200 and collects them, until one of them has `last`.
fn http(last: &'static str) -> (u16, std::thread::JoinHandle<String>) {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("address").port();
    let server = std::thread::spawn(move || {
        let mut all = String::new();
        while !all.contains(last) {
            let (mut c, _) = l.accept().expect("accept");
            c.set_read_timeout(Some(Duration::from_millis(300)))
                .expect("timeout");
            let mut block = [0u8; 4096];
            // One connection may carry several requests.
            while let Ok(n) = c.read(&mut block) {
                if n == 0 {
                    break;
                }
                all.push_str(&String::from_utf8_lossy(&block[..n]));
                if all.ends_with('}') {
                    c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                        .expect("write");
                }
            }
        }
        all
    });
    (port, server)
}

#[test]
fn awslogs_joins_multiline_events() {
    let home = folder("home-aws");
    if !image(&home, "aws") {
        return;
    }
    let (port, server) = http("second");
    let endpoint = format!("awslogs-endpoint=http://127.0.0.1:{port}");
    let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["run", "--rm", "--log-driver", "awslogs"])
        .args(["--log-opt", &endpoint])
        .args(["--log-opt", "awslogs-region=us-east-1"])
        .args(["--log-opt", "awslogs-group=g"])
        .args(["--log-opt", "awslogs-stream=s"])
        .args(["--log-opt", "awslogs-datetime-format=%Y-%m-%d"])
        .args(["bb", "sh", "-c"])
        .arg("echo '2024-01-31 first'; echo '  more'; echo '2024-02-01 second'")
        .env("ELFO_HOME", &home)
        .env("AWS_ACCESS_KEY_ID", "test")
        .env("AWS_SECRET_ACCESS_KEY", "test")
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader");
    assert!(o.status.success(), "{}", describe(&o));
    let requests = server.join().expect("server");
    for part in [
        "Logs_20140328.CreateLogStream",
        "Logs_20140328.PutLogEvents",
        "AWS4-HMAC-SHA256 Credential=test/",
        "\"message\":\"2024-01-31 first\\n  more\"",
        "\"message\":\"2024-02-01 second\"",
    ] {
        assert!(requests.contains(part), "{part} not in {requests}");
    }
}

#[test]
fn log_drivers_reach_unix_sockets_of_containers() {
    let home = folder("home-logunix");
    if !image(&home, "logunix") {
        return;
    }
    let shared = folder("shared-sockets");
    let volume = format!("{}:/s", shared.to_str().expect("utf8"));
    let socket = shared
        .join("a.sock")
        .to_str()
        .expect("utf8")
        .replace('\\', "/");
    for (kind, driver, scheme) in [
        ("stream", "fluentd", "unix"),
        ("stream", "syslog", "unix"),
        ("dgram", "syslog", "unixgram"),
    ] {
        let _ = std::fs::remove_file(shared.join("a.sock"));
        let collector = [
            "run",
            "-d",
            "--name",
            "collector",
            "-v",
            &volume,
            "bb",
            "netaddr",
            "collect",
            kind,
            "/s/a.sock",
        ];
        ok(&home, &collector);
        let logged = |what: &str| {
            let start = std::time::Instant::now();
            loop {
                let log = ok(&home, &["logs", "collector"]);
                if log.contains(what) || start.elapsed().as_secs() > 20 {
                    assert!(log.contains(what), "{driver} {kind}: {log}");
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        };
        logged("listening");
        // Another container that shares the volume reaches the socket too.
        if kind == "stream" {
            let other = [
                "-v",
                &volume,
                "bb",
                "netaddr",
                "say",
                "/s/a.sock",
                "from-another",
            ];
            ok(&home, &[&["run", "--rm"], &other[..]].concat());
            logged("from-another");
        }
        let address = format!("{driver}-address={scheme}:///{socket}");
        let flags = ["--log-driver", driver, "--log-opt", &address];
        let line = format!("through-{driver}-{kind}");
        run(&home, &flags, &format!("echo {line}"));
        logged(&line);
        ok(&home, &["rm", "-f", "collector"]);
    }
    let address = format!("syslog-address=unix:///{socket}.none");
    let error = fails(
        &home,
        &[
            "run",
            "--rm",
            "--log-driver",
            "syslog",
            "--log-opt",
            &address,
            "bb",
            "true",
        ],
    );
    assert!(error.contains("no such file or directory"), "{error}");
}

#[test]
fn awslogs_takes_the_role_of_the_instance() {
    let home = folder("home-imds");
    if !image(&home, "imds") {
        return;
    }
    let metadata = TcpListener::bind("127.0.0.1:0").expect("bind");
    let at = metadata.local_addr().expect("address");
    std::thread::spawn(move || {
        for mut c in metadata.incoming().flatten() {
            let mut request = [0u8; 4096];
            let n = c.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..n]).to_string();
            let body = if request.starts_with("PUT /latest/api/token") {
                "secret-token"
            } else if !request.contains("X-aws-ec2-metadata-token: secret-token") {
                continue;
            } else if request.contains("/instance-identity/document") {
                r#"{"region":"eu-west-3"}"#
            } else if request.contains("/security-credentials/builder ") {
                r#"{"AccessKeyId":"ROLEKEY","SecretAccessKey":"s","Token":"role-session"}"#
            } else {
                "builder"
            };
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let (port, server) = http("on-ec2");
    let endpoint = format!("awslogs-endpoint=http://127.0.0.1:{port}");
    let nothing = folder("no-aws-config").join("credentials");
    let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["run", "--rm", "--log-driver", "awslogs"])
        .args(["--log-opt", &endpoint, "--log-opt", "awslogs-group=g"])
        .args(["bb", "echo", "on-ec2"])
        .env("ELFO_HOME", &home)
        .env("AWS_EC2_METADATA_SERVICE_ENDPOINT", format!("http://{at}"))
        .env("AWS_SHARED_CREDENTIALS_FILE", nothing)
        .env_remove("AWS_ACCESS_KEY_ID")
        .env_remove("AWS_SECRET_ACCESS_KEY")
        .env_remove("AWS_REGION")
        .env_remove("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader");
    assert!(o.status.success(), "{}", describe(&o));
    let requests = server.join().expect("server");
    for part in ["Credential=ROLEKEY/", "/eu-west-3/logs/", "role-session"] {
        assert!(requests.contains(part), "{part} not in {requests}");
    }
}

/// A raw HTTP request to `port` on the loopback; the answer, headers included.
fn raw(port: u16, request: &str) -> String {
    let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return String::new();
    };
    let _ = c.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = c.write_all(request.as_bytes());
    let mut answer = Vec::new();
    let _ = c.read_to_end(&mut answer);
    String::from_utf8_lossy(&answer).to_string()
}

/// The events of a real CloudWatch Logs implementation (LocalStack) are the ones sent.
#[test]
fn awslogs_against_a_real_cloudwatch_service() {
    use std::os::windows::process::CommandExt;
    let docker = |args: &[&str]| {
        Command::new("docker")
            .args(args)
            .creation_flags(0x0800_0000)
            .output_in_time()
    };
    let have = docker(&["image", "inspect", "localstack/localstack:3.8"])
        .is_ok_and(|o| o.status.success());
    let home = folder("home-localstack");
    if !have || !image(&home, "localstack") {
        return;
    }
    let name = format!("elfo-localstack-{}", std::process::id());
    let started = docker(&[
        "run",
        "-d",
        "--rm",
        "--name",
        &name,
        "-p",
        "127.0.0.1::4566",
        "-e",
        "SERVICES=logs",
        "localstack/localstack:3.8",
    ])
    .expect("docker");
    assert!(started.status.success(), "{started:?}");
    let stop = || {
        let _ = docker(&["rm", "-f", &name]);
    };
    let mapped = docker(&["port", &name, "4566/tcp"]).expect("docker");
    let port: u16 = String::from_utf8_lossy(&mapped.stdout)
        .trim()
        .rsplit(':')
        .next()
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| {
            stop();
            panic!("no port for the service")
        });
    let deadline = std::time::Instant::now() + Duration::from_secs(150);
    while !raw(port, "GET /_localstack/health HTTP/1.0\r\nHost: x\r\n\r\n").contains(" 200 ") {
        if std::time::Instant::now() > deadline {
            stop();
            panic!("the service did not start");
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    let endpoint = format!("awslogs-endpoint=http://127.0.0.1:{port}");
    let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["run", "--rm", "--log-driver", "awslogs"])
        .args(["--log-opt", &endpoint])
        .args(["--log-opt", "awslogs-region=us-east-1"])
        .args(["--log-opt", "awslogs-group=real-group"])
        .args(["--log-opt", "awslogs-create-group=true"])
        .args(["--log-opt", "awslogs-stream=real-stream"])
        .args(["--log-opt", "awslogs-datetime-format=%Y-%m-%d"])
        .args(["bb", "sh", "-c"])
        .arg("echo '2024-01-31 first'; echo '  more'; echo '2024-02-01 second'")
        .env("ELFO_HOME", &home)
        .env("AWS_ACCESS_KEY_ID", "test")
        .env("AWS_SECRET_ACCESS_KEY", "test")
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader");
    let body = r#"{"logGroupName":"real-group","logStreamName":"real-stream"}"#;
    let request = format!(
        "POST / HTTP/1.0\r\nHost: x\r\nContent-Type: application/x-amz-json-1.1\r\n\
         X-Amz-Target: Logs_20140328.GetLogEvents\r\n\
         Authorization: AWS4-HMAC-SHA256 Credential=test/20240101/us-east-1/logs/aws4_request, \
         SignedHeaders=host, Signature=0\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let events = raw(port, &request);
    stop();
    assert!(o.status.success(), "{}", describe(&o));
    for part in ["2024-01-31 first\\n  more", "2024-02-01 second"] {
        assert!(events.contains(part), "{part} not in {events}");
    }
}
