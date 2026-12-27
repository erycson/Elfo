//! What `memory.current`, `memory.peak` and the swap of a container say, and whom the OOM killer
//! picks, against what Linux would charge: each fixture run takes known amounts of memory.

mod common;
use common::{InTime, describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .env("LOADER_TRACE", "1")
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader")
}

/// A folder of the test, with the image `charge:1` in its `home`.
fn image(name: &str) -> Option<(PathBuf, PathBuf)> {
    let charge = fixture("musl/charge");
    if !charge.is_file() {
        return None;
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-charge-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&charge, ctx.join("charge")).expect("copy");
    let text = "FROM scratch\nCOPY charge /charge\nENTRYPOINT [\"/charge\"]\n";
    std::fs::write(ctx.join("Dockerfile"), text).expect("write");
    let built = elfo(
        &home,
        &["build", "-t", "charge:1", ctx.to_str().expect("utf8")],
    );
    assert!(built.status.success(), "{}", describe(&built));
    Some((root, home))
}

/// One line of `stat`, in MiB.
#[derive(Debug)]
struct Stat {
    now: i64,
    peak: i64,
    swap: i64,
    kills: i64,
}

/// Runs the operations `ops` (see the fixture) with `memory` and `total` MiB, and gives the last
/// `stat` and all the output.
fn charged(home: &Path, memory: i64, total: i64, ops: &str) -> (Stat, String) {
    let (memory, total) = (
        format!("{memory}m"),
        match total {
            -1 => "-1".to_string(),
            t => format!("{t}m"),
        },
    );
    let mut args = vec!["run", "--rm", "-m", &memory, "--memory-swap", &total];
    args.extend(["--shm-size", "1g", "--tmpfs", "/t", "charge:1"]);
    args.extend(ops.split(' '));
    let o = elfo(home, &args);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    let last = out.lines().rfind(|l| l.starts_with("now="));
    let line = last.unwrap_or_else(|| panic!("{ops}: {}", describe(&o)));
    let field = |name: &str| {
        let of = line.split(' ').find_map(|f| f.strip_prefix(name));
        of.and_then(|v| v.parse().ok()).expect("a number")
    };
    let stat = Stat {
        now: field("now="),
        peak: field("peak="),
        swap: field("swap="),
        kills: field("kills="),
    };
    let why = String::from_utf8_lossy(&o.stderr);
    let why: Vec<&str> = why.lines().filter(|l| l.contains("oom kill")).collect();
    (stat, format!("{ops}:\n{out}{}", why.join("\n")))
}

/// What a container has besides what the programs ask for, in MiB: the data of the loader in each
/// process, which stands for what a kernel would have of them. Not its code nor the libraries of
/// Windows, which are more than this and depend on how it was built.
const LOADER: i64 = 8;

#[test]
fn all_that_is_shared_adds_up() {
    let Some((root, home)) = image("sum") else {
        return;
    };
    // Each kind once, all resident.
    let all = "shared:50 write:/dev/shm/a:50 map:/t/b:50:50 own:50 sleep:500 stat";
    let (s, out) = charged(&home, 300, 300, all);
    assert!((200..200 + LOADER).contains(&s.now), "{out}");
    assert!((200..200 + LOADER).contains(&s.peak), "{out}");
    assert_eq!((s.swap, s.kills), (0, 0), "{out}");
    // Given back, it is gone from the count of now.
    let less =
        "shared:50 write:/dev/shm/a:50 own:50 sleep:500 free remove:/dev/shm/a sleep:500 stat";
    let (s, out) = charged(&home, 300, 300, less);
    assert!((50..50 + LOADER).contains(&s.now), "{out}");
    assert!((150..150 + LOADER).contains(&s.peak), "{out}");

    // Of several processes, and most of it out of memory: Windows does not tell of shared pages
    // that it took out.
    for (ops, sum) in [
        ("shared:100", 100),
        ("{ shared:24 } { shared:24 } { shared:24 }", 72),
        ("{ own:24 } { own:24 } { own:24 }", 72),
        ("{ shared:50 } { write:/dev/shm/a:50 } { own:50 }", 150),
        ("{ map:/t/a:50:50 } { map:/dev/shm/a:50:50 }", 100),
    ] {
        let (s, out) = charged(&home, 40, 300, &format!("{ops} sleep:500 stat"));
        assert!(
            (sum..sum + LOADER).contains(&(s.now.max(39) + s.swap)),
            "{out}"
        );
        assert_eq!(s.kills, 0, "{out}");
    }

    // What a mapping only makes room for is not there.
    let (s, out) = charged(&home, 64, 64, "map:/dev/shm/a:200:10 sleep:500 stat");
    assert!(s.now < 10 + LOADER && s.kills == 0, "{out}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_peak_has_what_was_not_resident() {
    let Some((root, home)) = image("peak") else {
        return;
    };
    // A process that ends by a signal, its own or that of another one, says nothing first.
    for signal in [9, 15, 11] {
        let ops = format!("{{ own:80 signal:{signal} }} stat");
        let (s, out) = charged(&home, 200, 200, &ops);
        assert!(out.contains(&format!("child ended by {signal}")), "{out}");
        assert!((80..80 + LOADER).contains(&s.peak), "{out}");
    }
    // Without a bound for the swap there is nobody to kill, and still what to count.
    let (s, out) = charged(&home, 60, -1, "own:140 sleep:500 stat");
    assert!((80..80 + LOADER).contains(&s.swap), "{out}");
    assert_eq!((s.peak, s.kills), (60, 0), "{out}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_oom_killer_picks_as_linux_does() {
    let Some((root, home)) = image("victim") else {
        return;
    };
    // Two that share nothing with each other: over the limit together, and only together.
    let two = "{ shared:24 } { shared:24 } sleep:500 stat";
    let (s, out) = charged(&home, 40, 40, two);
    assert_eq!(s.kills, 1, "{out}");
    let (s, out) = charged(&home, 70, 70, two);
    assert_eq!(s.kills, 0, "{out}");

    // One that fills the container by a write and gives its own memory back at once: it is the one
    // killed, at that write. After it, what is in the container fits, and the largest would be
    // another process.
    for mb in [22, 24, 28, 40] {
        let ops = format!("{{ own:4 }} {{ own:40 write:/t/a:{mb} free }} sleep:200 stat");
        let (s, out) = charged(&home, 64, 64, &ops);
        assert!(out.contains("child ended by 9"), "{out}");
        assert_eq!(s.kills, 1, "{out}");
        assert!(s.now < 40, "{out}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
