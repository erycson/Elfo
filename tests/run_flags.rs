//! `run` flags about the image, the id file and the log, as Docker treats them.

mod common;
use common::{InTime, describe, fixture};
use std::path::Path;
use std::process::{Command, Output, Stdio};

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

fn fails(home: &Path, args: &[&str], message: &str) {
    let o = elfo(home, args);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        !o.status.success() && err.contains(message),
        "{args:?}: {}",
        describe(&o)
    );
}

#[test]
fn pull_cidfile_and_logging() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-run-flags-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);

    // The image that is not here is looked for; `never` does not.
    fails(
        &home,
        &["run", "--rm", "--pull", "never", "nada:1", "true"],
        "No such image: nada:1",
    );
    fails(
        &home,
        &["run", "--rm", "localhost:1/nada:1", "true"],
        "Unable to find image 'localhost:1/nada:1' locally",
    );
    fails(
        &home,
        &["run", "--rm", "--pull", "sometimes", "bb:1", "true"],
        "invalid pull option",
    );

    let cid = root.join("cid");
    let cid = cid.to_str().expect("utf8");
    ok(
        &home,
        &["run", "--name", "c", "--cidfile", cid, "bb:1", "true"],
    );
    let id = std::fs::read_to_string(cid).expect("cidfile");
    let ps = ok(&home, &["ps", "-a", "-q"]);
    assert_eq!(ps.trim(), id);
    fails(
        &home,
        &["run", "--cidfile", cid, "bb:1", "true"],
        "container ID file found",
    );

    // Rotation: only the newest lines are kept, and `logs` reads the older file too.
    let lines = "i=1; while [ $i -le 100 ]; do echo line$i; i=$((i+1)); done";
    ok(
        &home,
        &[
            "run",
            "--name",
            "r",
            "--log-opt",
            "max-size=100b",
            "--log-opt",
            "max-file=2",
            "bb:1",
            "sh",
            "-c",
            lines,
        ],
    );
    let log = ok(&home, &["logs", "r"]);
    let kept: Vec<&str> = log.lines().collect();
    assert!((12..25).contains(&kept.len()), "{log}");
    assert_eq!(kept.last(), Some(&"line100"), "{log}");
    let stamped = ok(&home, &["logs", "-t", "--tail", "1", "r"]);
    assert!(stamped.trim_end().ends_with("Z line100"), "{stamped}");
    assert_eq!(ok(&home, &["logs", "--until", "1h", "r"]), "");
    assert_eq!(
        ok(
            &home,
            &["inspect", "-f", "{{.HostConfig.LogConfig.Type}}", "r"]
        )
        .trim(),
        "json-file"
    );

    // `update` also reaches a container made by Compose.
    let file = root.join("compose.yaml");
    std::fs::write(
        &file,
        "name: upd\nservices:\n  web:\n    image: bb:1\n    command: sleep 30\n",
    )
    .expect("write");
    let file = file.to_str().expect("utf8");
    ok(&home, &["compose", "-f", file, "up", "-d"]);
    ok(&home, &["update", "-m", "200m", "upd-web-1"]);
    assert_eq!(
        ok(
            &home,
            &["inspect", "-f", "{{.HostConfig.Memory}}", "upd-web-1"]
        )
        .trim(),
        "209715200"
    );
    ok(&home, &["compose", "-f", file, "down", "-t", "1"]);

    // Detached, and without a log to read.
    ok(&home, &["run", "-d", "--name", "d", "bb:1", "echo", "um"]);
    ok(&home, &["wait", "d"]);
    assert_eq!(ok(&home, &["logs", "d"]).trim(), "um");
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "n",
            "--log-driver",
            "none",
            "bb:1",
            "echo",
            "um",
        ],
    );
    ok(&home, &["wait", "n"]);
    fails(
        &home,
        &["logs", "n"],
        "configured logging driver does not support reading",
    );
    fails(
        &home,
        &["run", "--rm", "--log-opt", "foo=1", "bb:1", "true"],
        "unknown log opt 'foo' for json-file log driver",
    );
    fails(
        &home,
        &["run", "--rm", "--log-driver", "nada", "bb:1", "true"],
        "error looking up logging plugin nada",
    );
    // During the start period the check runs every `--health-start-interval`.
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "h",
            "--health-cmd",
            "true",
            "--health-interval",
            "10m",
            "--health-start-period",
            "1m",
            "--health-start-interval",
            "100ms",
            "bb:1",
            "sleep",
            "30",
        ],
    );
    let status = || ok(&home, &["inspect", "-f", "{{.State.Health.Status}}", "h"]);
    let begin = std::time::Instant::now();
    while status().trim() != "healthy" && begin.elapsed().as_secs() < 20 {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(status().trim(), "healthy");
    ok(&home, &["rm", "-f", "h"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// `tmpfs` options: size, mode and owner are applied and `df` shows the size.
#[test]
fn tmpfs_options() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-tmpfs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);

    let script = "b=/bin/busybox; $b stat -c '%a %u' /x; \
        $b dd if=/dev/zero of=/x/a bs=64k count=32 2>/dev/null || echo full; \
        $b stat -c %s /x/a; $b df -k /x | $b tail -1";
    let out = ok(
        &home,
        &[
            "run",
            "--rm",
            "--tmpfs",
            "/x:size=1m,mode=750,uid=7",
            "bb:1",
            "/bin/sh",
            "-c",
            script,
        ],
    );
    assert!(out.starts_with("750 7\nfull\n1048576\n"), "{out}");
    assert!(
        out.contains("1024") && out.trim_end().ends_with("/x"),
        "{out}"
    );
    let out = ok(
        &home,
        &[
            "run",
            "--rm",
            "--mount",
            "type=tmpfs,target=/y,tmpfs-size=2m,tmpfs-mode=1700",
            "bb:1",
            "/bin/busybox",
            "stat",
            "-c",
            "%a",
            "/y",
        ],
    );
    assert_eq!(out.trim(), "1700");
    let _ = std::fs::remove_dir_all(&root);
}

/// `--memory` bounds the whole container: what `fork` shares counts once, and the excess is
/// killed with SIGKILL.
#[test]
fn memory_limit_is_of_the_container() {
    let hog = fixture("musl/memhog");
    if !hog.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-oom-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&hog, ctx.join("memhog")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY memhog /memhog\nENTRYPOINT [\"/memhog\"]\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "hog:1", ctx.to_str().expect("utf8")],
    );

    let shared = ok(
        &home,
        &["run", "--rm", "-m", "300m", "hog:1", "100", "5", "10"],
    );
    assert_eq!(shared.trim(), "ok=5 killed=0");

    let over = ok(
        &home,
        &[
            "run",
            "--name",
            "f",
            "-m",
            "300m",
            "--memory-swap",
            "300m",
            "hog:1",
            "10",
            "5",
            "80",
        ],
    );
    assert!(
        over.contains("killed=") && !over.contains("killed=0"),
        "{over}"
    );

    let o = elfo(
        &home,
        &[
            "run", "--name", "one", "-m", "100m", "hog:1", "200", "0", "0",
        ],
    );
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    let state = ok(
        &home,
        &[
            "inspect",
            "-f",
            "{{.State.OOMKilled}} {{.State.ExitCode}}",
            "one",
        ],
    );
    assert_eq!(state.trim(), "true 137");

    // Pages of zeros the program writes itself are charged too, though Windows forgets them
    // when it trims them.
    let zeros = [
        "run",
        "--rm",
        "-m",
        "16m",
        "--memory-swap",
        "200m",
        "hog:1",
        "400",
        "0",
        "0",
        "zeros",
    ];
    let o = elfo(&home, &zeros);
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));

    // As Docker does, `-m` alone gives as much swap as memory, and `-1` gives all of it.
    for swap in [&["-m", "100m"][..], &["-m", "100m", "--memory-swap", "-1"]] {
        let mut args = vec!["run", "--rm"];
        args.extend_from_slice(swap);
        args.extend_from_slice(&["hog:1", "130", "0", "0"]);
        assert_eq!(ok(&home, &args).trim(), "ok=0 killed=0", "{swap:?}");
    }

    // Without the OOM killer the container waits, until it gets more memory.
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "wait",
            "-m",
            "50m",
            "--memory-swap",
            "50m",
            "--oom-kill-disable",
            "hog:1",
            "120",
            "0",
            "0",
        ],
    );
    std::thread::sleep(std::time::Duration::from_secs(3));
    let running = ok(&home, &["inspect", "-f", "{{.State.Running}}", "wait"]);
    assert_eq!(running.trim(), "true");
    ok(
        &home,
        &["update", "-m", "200m", "--memory-swap", "200m", "wait"],
    );
    assert_eq!(ok(&home, &["wait", "wait"]).trim(), "0");
    ok(&home, &["rm", "f", "one", "wait"]);

    // Pages of zeros that are paged out count too, although Windows forgets them: killed every
    // time, however fast the program is.
    let busybox = fixture("alpine/busybox");
    if busybox.is_file() {
        let ctx = root.join("bb");
        std::fs::create_dir_all(&ctx).expect("create the folder");
        std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
        std::fs::write(
            ctx.join("Dockerfile"),
            "FROM scratch\nCOPY busybox /busybox\n",
        )
        .expect("write");
        ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
        for _ in 0..5 {
            let o = elfo(
                &home,
                &[
                    "run",
                    "--rm",
                    "-m",
                    "64m",
                    "bb:1",
                    "/busybox",
                    "dd",
                    "if=/dev/zero",
                    "of=/dev/null",
                    "bs=200M",
                    "count=1",
                ],
            );
            assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Out of memory, by the limit of the container or because Windows has no more to back what a
/// program mapped: whoever asked for it gets SIGKILL, soon, and the others go on.
#[test]
fn the_oom_killer_takes_the_guilty_one_and_the_others_go_on() {
    let starve = fixture("musl/starve");
    if !starve.is_file() {
        eprintln!("without the starve fixture: test skipped");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("oomguilty");
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&starve, ctx.join("starve")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY starve /starve\nENTRYPOINT [\"/starve\"]\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "starve:1", ctx.to_str().expect("utf8")],
    );
    let limit = ["-m", "64m", "--memory-swap", "64m"];
    // What Windows gives to each process, instead of all that the machine has.
    const COMMIT: usize = 4 << 30;
    for (name, options, program) in [
        ("limit", &limit[..], &["0", "400"][..]),
        // More than Windows gives, with and without a limit.
        ("commit", &[], &["2000"]),
        ("both", &["-m", "512m"], &["2000"]),
    ] {
        let start = std::time::Instant::now();
        let args = [&["run", "--name", name], options, &["starve:1"], program].concat();
        let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(&args)
            .env("ELFO_HOME", &home)
            .output_within(COMMIT)
            .expect("run the loader");
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        assert_eq!(
            String::from_utf8_lossy(&o.stdout).trim(),
            "hog 0x9\nother answers x, status 0",
            "{name}"
        );
        let took = start.elapsed();
        assert!(
            took < std::time::Duration::from_secs(20),
            "{name}: {took:?}"
        );
        let state = "{{.State.OOMKilled}} {{.State.ExitCode}}";
        let state = ok(&home, &["inspect", "-f", state, name]);
        assert_eq!(state.trim(), "true 0", "{name}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Under the limit, what a new process needs comes from the one that rests: it does not page
/// itself out for ever.
#[test]
fn a_new_process_gets_memory_from_one_at_rest() {
    let squeeze = fixture("musl/squeeze");
    if !squeeze.is_file() {
        eprintln!("without the squeeze fixture: test skipped");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("squeeze");
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&squeeze, ctx.join("squeeze")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY squeeze /squeeze\nENTRYPOINT [\"/squeeze\"]\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "squeeze:1", ctx.to_str().expect("utf8")],
    );
    let limit = ["run", "--rm", "-m", "128m", "--memory-swap", "1g"];
    // 600 passes over 64 MiB, half of what there is, with 400 MiB at rest: from RAM, some seconds
    // at most; from the page file each time, minutes.
    let start = std::time::Instant::now();
    let said = ok(
        &home,
        &[&limit[..], &["squeeze:1", "400", "64", "600"]].concat(),
    );
    assert!(said.contains("status 0"), "{said}");
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(20), "{took:?} {said}");
    let _ = std::fs::remove_dir_all(&root);
}

/// With `--memory`, what Windows notes about each page is per reservation, which it then does not
/// split: a large executable (mapped from its file), pieces of a mapping replaced or freed, and
/// the charge of both have to work all the same.
#[test]
fn memory_limit_allows_replacing_pieces_of_a_mapping() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-partmap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(ctx.join("tmp")).expect("create the folder");
    let mut program = std::fs::read(fixture("musl/partmap")).expect("fixture");
    std::fs::write(ctx.join("partmap"), &program).expect("write");
    // Over 4 MiB an executable is mapped from the file instead of copied.
    program.resize(5 << 20, 0);
    std::fs::write(ctx.join("large"), &program).expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY partmap large /\nCOPY tmp /tmp\nENTRYPOINT [\"/partmap\"]\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "part:1", ctx.to_str().expect("utf8")],
    );
    let run = |limits: &[&str], args: &[&str]| {
        elfo(
            &home,
            &[&["run", "--rm"][..], limits, &["part:1"], args].concat(),
        )
    };
    for limits in [&[][..], &["-m", "2g"]] {
        for args in [&[][..], &["exec", "/large"]] {
            let o = run(limits, args);
            assert_eq!(
                String::from_utf8_lossy(&o.stdout).trim(),
                "ok",
                "{limits:?} {args:?}: {}",
                describe(&o)
            );
        }
    }
    // What was freed is no longer charged.
    let o = run(
        &["-m", "100m", "--memory-swap", "100m"],
        &["reuse", "60", "10"],
    );
    assert!(o.status.success(), "{}", describe(&o));
    // Zeros written around a file mapped in the middle still are.
    let o = run(&["-m", "16m", "--memory-swap", "200m"], &["zeros", "400"]);
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn hosts_files_and_fixed_address() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-hosts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(ctx.join("hosts"), "127.0.0.1 from-the-image\n").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY hosts /etc/hosts\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);

    // The engine's files take the place of the image's, and the name is the short id.
    let out = ok(
        &home,
        &[
            "run",
            "--name",
            "h",
            "--add-host",
            "x:1.2.3.4",
            "bb:1",
            "sh",
            "-c",
            "PATH=/bin; busybox hostname; echo $HOSTNAME; busybox cat /etc/hosts",
        ],
    );
    let id = ok(&home, &["inspect", "h", "-f", "{{.Config.Hostname}}"]);
    let id = id.trim();
    assert_eq!(id.len(), 12, "{id}");
    let mut lines = out.lines();
    assert_eq!(lines.next(), Some(id), "{out}");
    assert_eq!(lines.next(), Some(id), "{out}");
    assert!(out.contains("1.2.3.4\tx\n"), "{out}");
    assert!(out.contains(&format!("\t{id}\n")), "{out}");
    assert!(!out.contains("from-the-image"), "{out}");

    let file = root.join("compose.yaml");
    std::fs::write(
        &file,
        "name: fixedip
services:
  db:
    image: bb:1
    command: busybox nc -lk -p 5000 -e /bin/busybox echo pong
    networks:
      n:
        ipv4_address: 172.28.0.10
  web:
    image: bb:1
    command: busybox sleep 60
    networks: [n]
networks:
  n:
    ipam:
      config:
        - subnet: 172.28.0.0/16
",
    )
    .expect("write");
    let file = file.to_str().expect("utf8");
    ok(&home, &["compose", "-f", file, "up", "-d"]);
    let out = elfo(
        &home,
        &[
            "compose",
            "-f",
            file,
            "exec",
            "-T",
            "web",
            "sh",
            "-c",
            "busybox sleep 2; busybox cat /etc/hosts; busybox nc 172.28.0.10 5000; busybox nc db 5000",
        ],
    );
    let inspect = ok(
        &home,
        &[
            "network",
            "inspect",
            "fixedip_n",
            "-f",
            "{{json .IPAM.Config}} {{range .Containers}}{{.IPv4Address}} {{end}}",
        ],
    );
    ok(&home, &["compose", "-f", file, "down", "-t", "1"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    // The other service is not in /etc/hosts: its name comes from the DNS server.
    assert!(!text.contains("\tdb\n"), "{}", describe(&out));
    assert!(text.ends_with("pong\npong\n"), "{}", describe(&out));
    assert!(inspect.contains("172.28.0.0/16"), "{inspect}");
    assert!(inspect.contains("172.28.0.10/16"), "{inspect}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn shared_pid_namespaces() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-pidns-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    ok(&home, &["run", "-d", "--name", "t", "bb:1", "sleep", "60"]);

    // The joiner sees the target's processes with their numbers, and the target sees the joiner's.
    let script = "busybox cat /proc/1/cmdline; echo; echo me=$$";
    let out = ok(
        &home,
        &[
            "run",
            "--rm",
            "--pid",
            "container:t",
            "bb:1",
            "sh",
            "-c",
            script,
        ],
    );
    assert!(out.contains("sleep\x0060"), "{out:?}");
    let me: u32 = out
        .trim()
        .rsplit('=')
        .next()
        .expect("me")
        .parse()
        .expect("pid");
    assert!(me > 100_000, "{out}");

    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "j",
            "--pid",
            "container:t",
            "bb:1",
            "sleep",
            "61",
        ],
    );
    // The host view numbers the others' processes by container.
    let host = ok(
        &home,
        &[
            "run", "--rm", "--pid", "host", "bb:1", "ps", "-o", "pid,args",
        ],
    );
    assert!(
        host.contains("sleep 60") && host.contains("sleep 61"),
        "{host}"
    );
    let kill = "busybox sleep 1; for p in /proc/[0-9]*; do \
                read -r a < $p/cmdline; case $a in *sleep61) kill -9 ${p#/proc/};; esac; done";
    ok(&home, &["exec", "t", "sh", "-c", kill]);
    assert_eq!(ok(&home, &["wait", "j"]).trim(), "137");

    // The namespace ends with its first container.
    ok(&home, &["rm", "-f", "j"]);
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "j",
            "--pid",
            "container:t",
            "bb:1",
            "sleep",
            "62",
        ],
    );
    ok(&home, &["stop", "-t", "1", "t"]);
    assert_eq!(ok(&home, &["wait", "j"]).trim(), "137");
    fails(
        &home,
        &["run", "--rm", "--pid", "container:t", "bb:1", "true"],
        "cannot join PID of a non running container",
    );
    ok(&home, &["rm", "-f", "j", "t"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn shared_ipc_namespaces() {
    let (busybox, ipc) = (fixture("alpine/busybox"), fixture("musl/ipc"));
    if !busybox.is_file() || !ipc.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-ipcns-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::copy(&ipc, ctx.join("ipc")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY ipc /bin/ipc\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "ipc:1", ctx.to_str().expect("utf8")],
    );

    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "a",
            "--ipc",
            "shareable",
            "--shm-size",
            "1m",
            "ipc:1",
            "/bin/ipc",
            "make",
        ],
    );
    for _ in 0..100 {
        if ok(&home, &["logs", "a"]).contains("ready") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // The joiner has the donor's /dev/shm, with its size.
    let out = ok(
        &home,
        &[
            "run",
            "--rm",
            "--ipc",
            "container:a",
            "ipc:1",
            "/bin/busybox",
            "sh",
            "-c",
            "busybox stat -f -c blocks=%b /dev/shm; /bin/ipc use",
        ],
    );
    assert!(out.contains("blocks=256"), "{out}");
    assert!(
        out.contains("from-sysv from-posix from-msg from-mq"),
        "{out}"
    );
    assert_eq!(ok(&home, &["wait", "a"]).trim(), "0");
    let answer = ok(&home, &["logs", "a"]);
    assert!(answer.contains("answer back-sysv back-posix"), "{answer}");

    // The namespace outlives its first container, and `host` is one for all who ask.
    ok(
        &home,
        &[
            "run", "-d", "--name", "h", "--ipc", "host", "ipc:1", "/bin/ipc", "make",
        ],
    );
    for _ in 0..100 {
        if ok(&home, &["logs", "h"]).contains("ready") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let out = ok(
        &home,
        &["run", "--rm", "--ipc", "host", "ipc:1", "/bin/ipc", "use"],
    );
    assert!(out.contains("from-sysv from-posix"), "{out}");
    assert_eq!(ok(&home, &["wait", "h"]).trim(), "0");
    ok(&home, &["rm", "h"]);

    // `private`, the default, cannot be joined.
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "p",
            "ipc:1",
            "/bin/busybox",
            "sleep",
            "30",
        ],
    );
    fails(
        &home,
        &[
            "run",
            "--rm",
            "--ipc",
            "container:p",
            "ipc:1",
            "/bin/ipc",
            "use",
        ],
        "non-shareable IPC",
    );
    // `none` mounts no /dev/shm.
    let out = ok(
        &home,
        &[
            "run",
            "--rm",
            "--ipc",
            "none",
            "ipc:1",
            "/bin/busybox",
            "ls",
            "/dev",
        ],
    );
    assert!(!out.contains("shm"), "{out}");
    ok(&home, &["rm", "-f", "a", "p"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Volumes are case sensitive (ext4 in Docker), and the guest sees and sets its CPUs.
#[test]
fn volume_case_and_cpus() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-case-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);

    let script = "b=/bin/busybox; echo 1 >/v/A; echo 2 >/v/a; $b mkdir /v/d; echo 3 >/v/d/X; \
        echo 4 >/v/d/x; $b cat /v/A /v/a /v/d/X /v/d/x";
    for volume in ["/v", "named:/v"] {
        let out = ok(
            &home,
            &["run", "--rm", "-v", volume, "bb:1", "/bin/sh", "-c", script],
        );
        assert_eq!(out, "1\n2\n3\n4\n", "{volume}");
    }
    // Whichever this test may use.
    let (mine, machine) = common::processors();
    let cpu = mine.trailing_zeros();
    let out = ok(
        &home,
        &[
            "run",
            "--rm",
            "--cpuset-cpus",
            &cpu.to_string(),
            "bb:1",
            "/bin/busybox",
            "grep",
            "Cpus",
            "/proc/self/status",
        ],
    );
    // As many digits as the machine has processors, by groups of 32.
    let width = machine.div_ceil(4) as usize;
    let mut mask = format!("{:0width$x}", 1u64 << cpu);
    if machine > 32 {
        mask.insert(width - 8, ',');
    }
    assert_eq!(
        out,
        format!("Cpus_allowed:\t{mask}\nCpus_allowed_list:\t{cpu}\n")
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The image files are read from the mapped image until they change; in a volume, neighbor files
/// keep their own identity, and a rename over a freed name keeps owner and mode.
#[test]
fn image_files_volume_identity_and_exec_user() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-mapped-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(ctx.join("text"), "abcdefgh\n").expect("write");
    std::fs::write(
        ctx.join("passwd"),
        "root:x:0:0::/:/bin/sh\nu:x:999:999::/:/bin/sh\n",
    )
    .expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY text /text\nCOPY passwd /etc/passwd\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let run = |script: &str| {
        ok(
            &home,
            &["run", "--rm", "-v", "/v", "bb:1", "/bin/sh", "-c", script],
        )
    };

    // Read, partly overwritten (the rest stays), grown, and truncated; also from a child process.
    let out = run(
        "b=/bin/busybox; $b cat /text; echo -n XY | $b dd of=/text conv=notrunc 2>&-; \
        ($b cat /text); $b truncate -s 4 /text; $b cat /text; echo; echo z >/text; $b cat /text",
    );
    assert_eq!(out, "abcdefgh\nXYcdefgh\nXYcd\nz\n");

    let out = run(
        "b=/bin/busybox; cd /v; for i in 1 2 3 4 5 6; do echo $i >f$i; done; \
        $b stat -c %i f1 f2 f3 f4 f5 f6 | $b sort -u | $b wc -l; \
        echo n >i; $b chown 999:999 i; echo m >s; $b chown 999:999 s; $b chmod 600 s; \
        exec 6<i; $b rm i; $b mv s i; $b stat -c '%u:%g %a' i",
    );
    assert_eq!(out, "6\n999:999 600\n");

    // `times` (the shell builtin) asks for the CPU time of the process.
    assert!(run("times").starts_with("0m"));

    // `exec` starts with the configured user, whatever the main process turned into.
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "who",
            "bb:1",
            "/bin/busybox",
            "su",
            "-s",
            "/bin/sh",
            "u",
            "-c",
            "exec /bin/busybox sleep 60",
        ],
    );
    let out = ok(&home, &["exec", "who", "/bin/busybox", "id", "-u"]);
    let stats = ok(
        &home,
        &[
            "stats",
            "--no-stream",
            "--format",
            "{{.Name}} {{.MemUsage}}",
            "who",
        ],
    );
    assert!(
        stats.starts_with("who ") && stats.contains("iB / "),
        "{stats}"
    );
    ok(&home, &["rm", "-f", "who"]);
    assert_eq!(out, "0\n");

    ok(&home, &["rmi", "-f", "bb:1"]);
    let left = std::fs::read_dir(home.join("images"))
        .expect("images")
        .filter_map(Result::ok)
        .any(|e| e.path().extension().is_some_and(|x| x == "flat"));
    assert!(!left, "rmi leaves the unpacked image behind");
    let _ = std::fs::remove_dir_all(&root);
}

/// An executable rewritten in place, keeping its size, is read again by the next `exec`.
#[test]
fn rewritten_executables_are_reread() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-reread-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nENTRYPOINT [\"/bin/sh\"]\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "bbr:1", ctx.to_str().expect("utf8")],
    );
    let script = "for i in 1 2 3 4 5 6; do echo \"#!/bin/sh\necho $i\" > /s; \
                  busybox chmod +x /s; /s; done";
    let out = ok(&home, &["run", "--rm", "bbr:1", "-c", script]);
    assert_eq!(out, "1\n2\n3\n4\n5\n6\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// Every mount Docker shows is in `/proc/mounts`, `mountinfo`, `df` and `statfs`, and is a
/// device of its own.
#[test]
fn mounts_show_as_on_docker() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-mounts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let out = ok(
        &home,
        &[
            "run",
            "--rm",
            "-v",
            "data:/data",
            "--tmpfs",
            "/run",
            "--tmpfs",
            "/small:size=1m",
            "--shm-size",
            "32m",
            "bb:1",
            "/bin/sh",
            "-c",
            "B=/bin/busybox; $B cat /proc/mounts; $B df /dev/shm /small; \
             $B stat -c 'dev %n %d' / /data /dev/shm /run /sys /etc/hosts; \
             echo x >/data/f; $B stat -c 'dev file %d' /data/f; \
             $B dd if=/dev/zero of=/small/f bs=1M count=2 2>&1; true",
        ],
    );
    for line in [
        "overlay / overlay rw,relatime 0 0",
        "devpts /dev/pts devpts",
        "cgroup /sys/fs/cgroup cgroup2 ro,",
        "shm /dev/shm tmpfs rw,nosuid,nodev,noexec,relatime,size=32768k 0 0",
        "tmpfs /run tmpfs rw,",
        "/dev/sda1 /data ext4 rw,relatime 0 0",
        "/dev/sda1 /etc/hosts ext4",
        "dev / 2\n",
        "dev /data 2049\n",
        "dev file 2049\n",
        "dev /dev/shm 10\n",
        "dev /sys 7\n",
        "No space left on device",
    ] {
        assert!(out.contains(line), "{line}: {out}");
    }
    let df: Vec<Vec<&str>> = out
        .lines()
        .filter(|l| l.ends_with("% /dev/shm") || l.ends_with("% /small"))
        .map(|l| l.split_whitespace().collect())
        .collect();
    assert_eq!(df.len(), 2, "{out}");
    assert_eq!((df[0][0], df[0][1]), ("shm", "32768"), "{out}");
    assert_eq!((df[1][0], df[1][1]), ("tmpfs", "1024"), "{out}");
    let _ = std::fs::remove_dir_all(&root);
}

/// `docker volume create --opt` of the `local` driver: memory, a bind and a share.
#[test]
fn volume_driver_types() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-volume-types-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    let (bound, shared) = (root.join("bound"), root.join("shared"));
    for dir in [&ctx, &bound, &shared] {
        std::fs::create_dir_all(dir).expect("create the folder");
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let create = |name: &str, options: &[&str]| {
        let mut args = vec!["volume", "create"];
        for o in options {
            args.extend_from_slice(&["--opt", o]);
        }
        args.push(name);
        ok(&home, &args);
    };
    create("vt", &["type=tmpfs", "device=tmpfs", "o=size=1m,uid=7"]);
    let device = format!("device={}", bound.to_str().expect("utf8"));
    create("vb", &["type=none", "o=bind", &device]);
    fails(
        &home,
        &["volume", "create", "--opt", "bogus=1", "x"],
        "invalid option",
    );
    let mut script = "B=/bin/busybox; $B grep ' /t ' /proc/mounts; $B stat -c 'uid %u' /t; \
                      echo kept >/b/f"
        .to_string();
    let mut args = vec!["run", "--rm", "-v", "vt:/t", "-v", "vb:/b"];
    // The share of the drive, where this account reaches it.
    let text = shared.to_string_lossy().to_string();
    let (drive, rest) = text.split_once(':').expect("a drive");
    let share = format!("//localhost/{drive}${}", rest.replace('\\', "/"));
    let reachable = std::path::Path::new(&share.replace('/', "\\")).is_dir();
    if reachable {
        create("vc", &["type=cifs", &format!("device={share}"), "o=ro=0"]);
        args.extend_from_slice(&["-v", "vc:/c"]);
        script.push_str(
            "; $B mkdir /c/d; echo over >/c/d/f; $B mv /c/d/f /c/d/g; $B cat /c/d/g; $B ls /c/d; \
             $B grep ' /c ' /proc/mounts",
        );
    }
    args.extend_from_slice(&["bb:1", "/bin/sh", "-c", &script]);
    let out = ok(&home, &args);
    assert!(out.contains("tmpfs /t tmpfs") && out.contains("size=1024k") && out.contains("uid 7"));
    assert_eq!(
        std::fs::read_to_string(bound.join("f")).expect("written to the folder"),
        "kept\n"
    );
    if reachable {
        assert!(
            out.contains("over\ng\n") && out.contains(" /c cifs "),
            "{out}"
        );
        assert_eq!(
            std::fs::read_to_string(shared.join("d").join("g")).expect("written to the share"),
            "over\n"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// `--blkio-weight` shares the disk between containers in proportion, and the entry of the disk
/// in `--blkio-weight-device` replaces it.
#[test]
fn block_io_weights_are_proportions() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-blkio-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx, volume) = (root.join("home"), root.join("ctx"), root.join("volume"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::create_dir_all(&volume).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\n",
    )
    .expect("write");
    std::fs::write(
        volume.join("run.sh"),
        // Both measure the same seconds, most of them in reads and not in new processes.
        "B=/bin/busybox\n$B truncate -s 256M /v/f$1\n\
         echo >/v/ready$1; until [ -e /v/readylight -a -e /v/readyheavy ]; do $B sleep 0.05; done\n\
         end=$(($($B date +%s)+6)); n=0\n\
         while [ $($B date +%s) -lt $end ]; do $B dd if=/v/f$1 of=/dev/null bs=64k 2>/dev/null; n=$((n+1)); done\n\
         echo $n\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let mount = format!("{}:/v", volume.display());
    let passes = |name: &str, flags: &[&str]| -> u64 {
        let mut args = vec!["run", "--rm", "-v", &mount];
        args.extend_from_slice(flags);
        args.extend_from_slice(&["bb:1", "/bin/sh", "/v/run.sh", name]);
        ok(&home, &args).trim().parse().expect("passes")
    };
    let (light, heavy) = std::thread::scope(|s| {
        let light = s.spawn(|| passes("light", &["--blkio-weight", "100"]));
        let heavy = s.spawn(|| {
            passes(
                "heavy",
                &[
                    "--blkio-weight",
                    "10",
                    "--blkio-weight-device",
                    "/dev/sda:800",
                ],
            )
        });
        (light.join().expect("light"), heavy.join().expect("heavy"))
    });
    // Eight to one while both read, and what one does between two passes of the other is free.
    assert!(heavy > light * 2, "light {light}, heavy {heavy}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Containers that run at the same time see one content in a `tmpfs` volume, filled by the first
/// from its image, and the last to stop takes it away.
#[test]
fn tmpfs_volume_is_shared_between_running_containers() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-shared-tmpfs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(ctx.join("seed"), "from-image\n").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY seed /data/seed\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    ok(
        &home,
        &[
            "volume",
            "create",
            "--opt",
            "type=tmpfs",
            "--opt",
            "device=tmpfs",
            "sh",
        ],
    );
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "first",
            "-v",
            "sh:/data",
            "bb:1",
            "/bin/sh",
            "-c",
            "B=/bin/busybox; echo from-first > /data/a; \
             while [ ! -e /data/b ]; do $B sleep 0.2; done; $B cat /data/b",
        ],
    );
    let out = ok(
        &home,
        &[
            "run",
            "--rm",
            "-v",
            "sh:/mnt/other",
            "bb:1",
            "/bin/sh",
            "-c",
            "B=/bin/busybox; while [ ! -e /mnt/other/a ]; do $B sleep 0.2; done; \
             $B cat /mnt/other/seed /mnt/other/a; $B mv /mnt/other/a /a && echo moved; \
             echo from-second > /mnt/other/b",
        ],
    );
    assert_eq!(out, "from-image\nfrom-first\nmoved\n");
    ok(&home, &["wait", "first"]);
    assert_eq!(ok(&home, &["logs", "first"]), "from-second\n");
    ok(&home, &["rm", "first"]);
    let left = ok(
        &home,
        &[
            "run",
            "--rm",
            "-v",
            "sh:/v",
            "bb:1",
            "/bin/busybox",
            "ls",
            "/v",
        ],
    );
    assert_eq!(left, "");
    let _ = std::fs::remove_dir_all(&root);
}

/// `vers`, `port` and `username`/`password` of a `cifs` volume, against this machine's own
/// server, reached also through another port of the loopback.
#[test]
fn cifs_volume_options() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-cifs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx, shared) = (root.join("home"), root.join("ctx"), root.join("shared"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::create_dir_all(&shared).expect("create the folder");
    // The share of the drive, where this account reaches it.
    let text = shared.to_string_lossy().to_string();
    let (drive, rest) = text.split_once(':').expect("a drive");
    let inside = format!("{drive}${}", rest.replace('\\', "/"));
    if !Path::new(&format!(r"\\localhost\{}", inside.replace('/', "\\"))).is_dir() {
        return;
    }
    std::fs::write(shared.join("f"), "from-share\n").expect("write");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let create = |name: &str, server: &str, o: &str| {
        let device = format!("device=//{server}/{inside}");
        let o = format!("o={o}");
        ok(
            &home,
            &[
                "volume",
                "create",
                "--opt",
                "type=cifs",
                "--opt",
                &device,
                "--opt",
                &o,
                name,
            ],
        );
    };
    let cat = |volume: &str| {
        let mount = format!("{volume}:/c");
        elfo(
            &home,
            &[
                "run",
                "--rm",
                "-v",
                &mount,
                "bb:1",
                "/bin/busybox",
                "cat",
                "/c/f",
            ],
        )
    };
    let reads = |volume: &str| {
        let o = cat(volume);
        assert_eq!(
            String::from_utf8_lossy(&o.stdout),
            "from-share\n",
            "{}",
            describe(&o)
        );
    };
    let refused = |volume: &str, message: &str| {
        let o = cat(volume);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            !o.status.success() && err.contains(message),
            "{}",
            describe(&o)
        );
    };
    create("v30", "localhost", "vers=3.0");
    reads("v30");
    create("vbad", "localhost", "vers=9.0");
    refused("vbad", "unknown vers= value");
    let net = |args: &[&str]| {
        Command::new("net")
            .args(args)
            .output_in_time()
            .expect("run net")
            .stdout
    };
    // Another port is something Windows 11 24H2 brought.
    if !String::from_utf8_lossy(&net(&["help", "use"])).contains("/TCPPORT") {
        return;
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
    let port = listener.local_addr().expect("address").port();
    let used = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = std::sync::Arc::clone(&used);
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            seen.store(true, std::sync::atomic::Ordering::SeqCst);
            let Ok(server) = std::net::TcpStream::connect("127.0.0.1:445") else {
                continue;
            };
            let pair = (client.try_clone(), server.try_clone());
            let (Ok(mut from), Ok(mut to)) = pair else {
                continue;
            };
            let (mut client, mut server) = (client, server);
            std::thread::spawn(move || std::io::copy(&mut from, &mut server));
            std::thread::spawn(move || std::io::copy(&mut to, &mut client));
        }
    });
    // Credentials that are no one's: the server must refuse them.
    create(
        "vwho",
        "127.0.0.2",
        &format!("port={port},username=elfo-no-such-user,password=elfo-wrong"),
    );
    refused("vwho", "error while mounting volume");
    create("vport", "127.0.0.1", &format!("port={port},vers=3.1.1"));
    reads("vport");
    assert!(used.load(std::sync::atomic::Ordering::SeqCst));
    net(&["use", &format!(r"\\127.0.0.1\{drive}$"), "/delete", "/y"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// FIFOs, Unix sockets (with `SCM_RIGHTS`, memfd, eventfd and timerfd too) and inotify between two containers that share a
/// volume, on disk or in memory; abstract socket names stay in each network namespace.
#[test]
fn containers_meet_in_a_volume() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-meet-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(fixture("musl/share"), ctx.join("share")).expect("copy");
    std::fs::write(ctx.join("Dockerfile"), "FROM scratch\nCOPY share /share\n").expect("write");
    ok(
        &home,
        &["build", "-t", "meet:1", ctx.to_str().expect("utf8")],
    );
    ok(&home, &["volume", "create", "disk"]);
    ok(
        &home,
        &[
            "volume",
            "create",
            "--opt",
            "type=tmpfs",
            "--opt",
            "device=tmpfs",
            "memory",
        ],
    );
    for volume in ["disk:/v", "memory:/v"] {
        let server = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args([
                "run", "--rm", "--tmpfs", "/scratch", "-v", volume, "meet:1", "/share", "serve",
                "/v",
            ])
            .env("ELFO_HOME", &home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_in_time()
            .expect("run the loader");
        let client = ok(
            &home,
            &[
                "run", "--rm", "--tmpfs", "/scratch", "-v", volume, "meet:1", "/share", "connect",
                "/v",
            ],
        );
        let given = |dir| {
            format!(
                "{dir}: Mine, and theirs, mode 640, size 9437184 9437184, position 16\n\
                 child reads Mine, and theirs\nchild reads far\nunlinked far, gone\n"
            )
        };
        assert_eq!(
            client,
            format!(
                "abstract refused\nreply world\nthrough a pipe\nthrough a file\n{}{}told, code -3\nqueue from the server\n\
                 watched\neventfd 5\nmapped answered\ngrown\ndatagram pong\n",
                given("/dev/shm"),
                given("/scratch")
            ),
            "{volume}"
        );
        let server = server.wait_with_output().expect("wait for the server");
        assert_eq!(
            String::from_utf8_lossy(&server.stdout),
            "fifo written\npeer uid 0\nstream hello\nepoll 7\nmine, , mode 600, size 6\n\
             mine, , mode 600, size 6\nqueue from the client, priority 1\nwatch 1: one\n\
             watch 1: ignored\nagain Invalid argument\nwatch 3: theirs\nthen quiet\nmemfd in memory\ntimer 1\nclosed memfd kept\n\
             datagram ping\ninotify\n",
            "{volume}: {}",
            describe(&server)
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The lines a running guest prints, as they come. The deadline is only a safety net.
struct Lines(std::sync::mpsc::Receiver<String>);

impl Lines {
    fn of(out: std::process::ChildStdout) -> Lines {
        use std::io::BufRead;
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                if send.send(line + "\n").is_err() {
                    break;
                }
            }
        });
        Lines(receive)
    }

    /// The next line; `None` once the output is closed.
    fn next(&self) -> Option<String> {
        use std::sync::mpsc::RecvTimeoutError;
        match self.0.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(line) => Some(line),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => panic!("the guest said nothing for a minute"),
        }
    }

    /// Reads into `seen` until `done` says so.
    fn until(&self, seen: &mut String, done: impl Fn(&str) -> bool) {
        while !done(seen) {
            let line = self.next();
            seen.push_str(&line.unwrap_or_else(|| panic!("the output ended: {seen}")));
        }
    }
}

/// What Windows changes in a bind mount reaches inotify in the guest, and what the guest does
/// there itself is told once.
#[test]
fn host_writes_in_a_bind_raise_inotify() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-hostwatch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx, data) = (root.join("home"), root.join("ctx"), root.join("data"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::create_dir_all(data.join("sub")).expect("create the folder");
    let single = root.join("single");
    std::fs::write(&single, "one\n").expect("write");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("watch.sh"),
        "B=/bin/busybox\n\
         $B mkdir /probe\n\
         $B inotifyd - /data:nymwdc /data/sub:nymwdc /single:cw /probe:n & P=$!\n\
         until [ -e /data/go ]; do $B touch /probe/x; $B rm /probe/x; $B sleep 0.1; done\n\
         echo own > /data/own; $B mv /data/own /data/own2; $B rm /data/own2\n\
         echo ready\n\
         until [ -e /data/end ]; do $B sleep 0.1; done\n\
         $B kill $P\n",
    )
    .expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY watch.sh /watch.sh\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let mut run = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["run", "--rm", "-v"])
        .arg(format!("{}:/data", data.display()))
        .arg("-v")
        .arg(format!("{}:/single", single.display()))
        .args(["bb:1", "/bin/busybox", "sh", "/watch.sh"])
        .env("ELFO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
    let out = Lines::of(run.stdout.take().expect("piped"));
    let mut before = String::new();
    // The watches are there once the probe is told.
    out.until(&mut before, |s| s.contains("n\t/probe\tx\n"));
    std::fs::write(data.join("go"), "").expect("write");
    out.until(&mut before, |s| {
        s.contains("ready\n") && s.contains("d\t/data\town2\n")
    });
    let mut after = String::new();
    // Each change is told before the next is made.
    let mut told = |end: &str| out.until(&mut after, |s| s.ends_with(end));
    std::fs::write(data.join("h"), "host\n").expect("write");
    told("w\t/data\th\n");
    std::fs::rename(data.join("h"), data.join("sub").join("h2")).expect("rename");
    told("y\t/data/sub\th2\n");
    std::fs::remove_file(data.join("sub").join("h2")).expect("remove");
    told("d\t/data/sub\th2\n");
    std::fs::write(&single, "two\n").expect("write");
    told("w\t/single\n");
    std::fs::create_dir(data.join("stop")).expect("create");
    told("n\t/data\tstop\n");
    std::fs::write(data.join("end"), "").expect("write");
    while let Some(line) = out.next() {
        after.push_str(&line);
    }
    assert!(run.wait().expect("wait").success());
    // The guest's own changes, each told once.
    let all = format!("{before}{after}");
    for event in [
        "n\t/data\town\n",
        "m\t/data\town\n",
        "y\t/data\town2\n",
        "d\t/data\town2\n",
    ] {
        assert_eq!(all.matches(event).count(), 1, "{event:?} in {all}");
    }
    let mut lines: Vec<&str> = after
        .lines()
        .filter(|l| {
            !["/probe", "\tgo", "\tend", "\town", "ready"]
                .iter()
                .any(|n| l.contains(n))
        })
        .collect();
    lines.dedup();
    // Who writes on Windows may be kept from the processor between creating the file and writing
    // it for longer than a file is quiet: it is then told as two writes.
    while let Some(i) = (4..lines.len()).find(|&i| lines[i - 3..i - 1] == lines[i - 1..=i]) {
        lines.drain(i - 1..=i);
    }
    assert_eq!(
        lines,
        [
            "n\t/data\th",
            "c\t/data\th",
            "w\t/data\th",
            "m\t/data\th",
            "y\t/data/sub\th2",
            "d\t/data/sub\th2",
            "c\t/single",
            "w\t/single",
            "n\t/data\tstop",
        ],
        "{after} BEFORE {before}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Many changes of the guest in a bind mount, one after the other: each is told once, however
/// long the guest is kept from the processor between making it and saying so.
#[test]
fn what_a_guest_does_in_a_bind_is_told_once() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-toldonce-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx, data) = (root.join("home"), root.join("ctx"), root.join("data"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::create_dir_all(&data).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("many.sh"),
        "B=/bin/busybox\n\
         $B inotifyd - /data:nmyd >/ev & P=$!\n\
         until $B grep -q probe /ev; do $B touch /data/probe; $B rm /data/probe; $B sleep 0.1; done\n\
         i=0\n\
         while [ $i -lt 40 ]; do\n\
         i=$((i+1)); echo x >/data/f$i; $B mv /data/f$i /data/g$i; $B rm /data/g$i\n\
         done\n\
         $B touch /data/last\n\
         until $B grep -q last /ev; do $B sleep 0.1; done\n\
         $B sleep 0.5\n\
         $B kill $P\n\
         $B cat /ev\n",
    )
    .expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY many.sh /many.sh\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let volume = format!("{}:/data", data.display());
    let args = [
        "run",
        "--rm",
        "-v",
        &volume,
        "bb:1",
        "/bin/busybox",
        "sh",
        "/many.sh",
    ];
    let out = ok(&home, &args);
    let seen: Vec<&str> = (out.lines())
        .filter(|l| !l.ends_with("\tprobe") && !l.ends_with("\tlast"))
        .collect();
    let mut expected = Vec::new();
    for i in 1..=40 {
        for (event, name) in [("n", "f"), ("m", "f"), ("y", "g"), ("d", "g")] {
            expected.push(format!("{event}\t/data\t{name}{i}"));
        }
    }
    assert_eq!(seen, expected, "{out}");
    let _ = std::fs::remove_dir_all(&root);
}

/// As on Linux, a file is closed only when the last descriptor of its open description is:
/// duplicates and the descriptors a forked child holds count.
#[test]
fn inotify_tells_a_close_by_the_last_descriptor() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-lastclose-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("close.sh"),
        "B=/bin/busybox\n\
         $B mkdir /t /t/d\n\
         $B inotifyd - /t/d:nw >/t/ev & W=$!\n\
         until [ -s /t/ev ]; do echo >/t/d/probe; $B sleep 0.1; done\n\
         exec 3>/t/d/f 4>&3\n\
         exec 3>&-\n\
         $B touch /t/d/one-left\n\
         exec 4>&-\n\
         exec 3>/t/d/g\n\
         (until [ -e /t/go ]; do $B sleep 0.1; done; $B touch /t/d/child-ends) &\n\
         exec 3>&-\n\
         $B touch /t/go\n\
         wait $!\n\
         exec 3>/t/d/h\n\
         $B true 3>&-\n\
         $B touch /t/d/child-gone\n\
         exec 3>&-\n\
         until $B grep -q '^w.*h$' /t/ev; do $B sleep 0.1; done\n\
         $B kill $W\n\
         $B cat /t/ev\n",
    )
    .expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY close.sh /close.sh\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let out = ok(
        &home,
        &["run", "--rm", "bb:1", "/bin/busybox", "sh", "/close.sh"],
    );
    // The close events of the files, among the creations.
    let order: Vec<&str> = out
        .lines()
        .filter_map(|l| {
            let mut field = l.split('\t');
            let (event, name) = (field.next()?, field.nth(1)?);
            match (event, name) {
                ("w", "f" | "g" | "h") => Some(name),
                ("n", "one-left" | "child-ends" | "child-gone") => Some(name),
                _ => None,
            }
        })
        .collect();
    assert_eq!(
        order,
        ["one-left", "f", "child-ends", "g", "child-gone", "h"],
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// `docker cp` into a running container's own files is seen by its watchers, as new files that
/// take the place of the old ones; a volume's mount point cannot be removed or replaced.
#[test]
fn cp_raises_inotify_and_a_mount_point_is_busy() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-cpwatch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    let (single, from) = (root.join("single"), root.join("one"));
    std::fs::write(&single, "keep\n").expect("write");
    std::fs::write(&from, "copied\n").expect("write");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("watch.sh"),
        "B=/bin/busybox\n\
         $B rm /single 2>&1; $B mv /single /moved 2>&1\n\
         $B mkdir /t /t/d /t/probe\n\
         $B inotifyd - /t/d:nwyd /t/probe:n & P=$!\n\
         until [ -e /t/go ]; do $B touch /t/probe/x; $B rm /t/probe/x; $B sleep 0.1; done\n\
         echo ready\n\
         until [ -f /t/stop ]; do $B sleep 0.2; done\n\
         $B kill $P\n",
    )
    .expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY watch.sh /watch.sh\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let name = format!("cpwatch-{}", std::process::id());
    let mut run = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["run", "--rm", "--name", &name, "-v"])
        .arg(format!("{}:/single", single.display()))
        .args(["bb:1", "/bin/busybox", "sh", "/watch.sh"])
        .env("ELFO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
    let out = Lines::of(run.stdout.take().expect("piped"));
    let from = from.to_str().expect("utf8");
    let mut before = String::new();
    // The watches are there once the probe is told.
    out.until(&mut before, |s| s.contains("n\t/t/probe\tx\n"));
    ok(&home, &["cp", from, &format!("{name}:/t/go")]);
    out.until(&mut before, |s| s.contains("ready\n"));
    assert_eq!(before.matches("Resource busy").count(), 2, "{before}");
    ok(&home, &["cp", from, &format!("{name}:/t/d/one")]);
    ok(&home, &["cp", from, &format!("{name}:/t/d/one")]);
    fails(&home, &["cp", from, &format!("{name}:/single")], "busy");
    // All is told before the guest is let go.
    let events = |s: &str| {
        let mut v: Vec<String> = s
            .lines()
            .filter(|l| l.contains("\t/t/d\t"))
            .map(String::from)
            .collect();
        v.dedup();
        v
    };
    let mut after = String::new();
    out.until(&mut after, |s| events(s).len() >= 5);
    ok(&home, &["cp", from, &format!("{name}:/t/stop")]);
    while let Some(line) = out.next() {
        after.push_str(&line);
    }
    assert!(run.wait().expect("wait").success());
    assert_eq!(
        events(&after),
        [
            "n\t/t/d\tone",
            "w\t/t/d\tone",
            "d\t/t/d\tone",
            "n\t/t/d\tone",
            "w\t/t/d\tone",
        ],
        "{after}"
    );
    assert_eq!(std::fs::read(&single).expect("read"), b"keep\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// The process that was following the host's changes for a watch exits: a forked child that
/// holds the same inotify instance goes on being told.
#[test]
fn a_forked_child_takes_over_the_host_changes() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-heir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx, data) = (root.join("home"), root.join("ctx"), root.join("data"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::create_dir_all(&data).expect("create the folder");
    std::fs::copy(fixture("musl/inotify"), ctx.join("inotify")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY inotify /inotify\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "heir:1", ctx.to_str().expect("utf8")],
    );
    let mut run = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["run", "--rm", "-v"])
        .arg(format!("{}:/data", data.display()))
        .args(["heir:1", "/inotify", "heir", "/data"])
        .env("ELFO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
    let out = Lines::of(run.stdout.take().expect("piped"));
    let mut before = String::new();
    out.until(&mut before, |s| s.ends_with("parent gone 0\n"));
    // The child takes over when it finds its parent gone, which it tells by telling a change.
    let mut after = String::new();
    for n in 0..600 {
        std::fs::write(data.join(format!("probe{n}")), "x").expect("write");
        if let Ok(line) = out.0.recv_timeout(std::time::Duration::from_millis(100)) {
            after.push_str(&line);
            break;
        }
    }
    assert!(after.starts_with("heir probe"), "it never took over");
    std::fs::write(data.join("host"), "x").expect("write");
    out.until(&mut after, |s| s.ends_with("heir host\n"));
    std::fs::write(data.join("end"), "x").expect("write");
    while let Some(line) = out.next() {
        after.push_str(&line);
    }
    assert!(run.wait().expect("wait").success());
    let told: String = after
        .split_inclusive('\n')
        .filter(|l| !l.starts_with("heir probe"))
        .collect();
    assert_eq!(told, "heir host\nheir end\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// With no sandbox no loader stands outside the container. Its processes cannot kill the first one
/// (pid_namespaces(7)), and `ps` does not list one killed from outside.
#[test]
fn a_killed_container_without_sandbox_leaves_no_record() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-rm-killed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let bare = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", &home)
            .env("ELFO_SANDBOX", "0")
            .stdin(Stdio::null())
            .output_in_time()
            .expect("run the loader")
    };
    let records = || {
        std::fs::read_dir(home.join("containers")).map_or(0, |d| {
            d.flatten()
                .filter(|e| e.path().join("spec").is_file())
                .count()
        })
    };

    let out = bare(&[
        "run",
        "--rm",
        "bb:1",
        "/bin/sh",
        "-c",
        "(kill -9 1); exit 3",
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_eq!(records(), 0, "{}", describe(&out));

    let sleep = ["/bin/busybox", "sleep", "60"];
    let out = bare(&[&["run", "-d", "--rm", "--name", "out", "bb:1"][..], &sleep].concat());
    assert!(out.status.success(), "{}", describe(&out));
    // Not `State.Pid`: with that one gone, its launcher would remove the record itself.
    let pid = std::fs::read_dir(home.join("run"))
        .expect("registry")
        .flatten()
        .find(|e| std::fs::read_to_string(e.path()).is_ok_and(|t| t.contains("name=out\n")))
        .and_then(|e| e.file_name().into_string().ok())
        .expect("a running container");
    let killed = Command::new("taskkill")
        .args(["/F", "/PID", pid.trim()])
        .output_in_time()
        .expect("run taskkill");
    assert!(killed.status.success(), "{}", describe(&killed));
    // `taskkill` returns before the process is gone.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let listed = ok(&home, &["ps", "-a", "-q"]);
        if records() == 0 {
            // The listing that settled the record did not show it.
            assert_eq!(listed.trim(), "", "{listed}");
            break;
        }
        assert!(std::time::Instant::now() < end, "the record stays");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = std::fs::remove_dir_all(&root);
}
