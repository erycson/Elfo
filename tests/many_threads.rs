//! A program with many threads under a memory limit, and what a container says of its processors.

mod common;
use common::{InTime, describe, fixture, run_loader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader")
}

/// An image with only the program `name` of the fixtures, and the folder (named by `test`) to
/// delete at the end.
fn image(test: &str, name: &str) -> Option<(PathBuf, PathBuf)> {
    let program = fixture(&format!("musl/{name}"));
    if !program.is_file() {
        return None;
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&program, ctx.join("program")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY program /program\nENTRYPOINT [\"/program\"]\n",
    )
    .expect("write");
    let o = elfo(&home, &["build", "-t", "p:1", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    Some((root, home))
}

#[test]
fn a_process_has_more_than_a_thousand_threads() {
    let program = fixture("musl/manythreads");
    if !program.is_file() {
        return;
    }
    let o = run_loader(&program, &["3000", "8192"], &[]);
    assert!(o.status.success(), "{}", describe(&o));
    assert!(String::from_utf8_lossy(&o.stdout).starts_with("threads=3000 error=none"));
}

#[test]
fn who_waits_runs_first_on_a_busy_processor() {
    let program = fixture("musl/busyturn");
    if !program.is_file() {
        return;
    }
    let o = run_loader(&program, &[], &[]);
    assert!(o.status.success(), "{}", describe(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    let counts: Vec<u32> = (out.trim().split(' '))
        .map(|f| {
            f.split('=')
                .nth(1)
                .and_then(|n| n.parse().ok())
                .expect("a number")
        })
        .collect();
    // In the two seconds of each. One turn of the busy ones for each would make it some fifty.
    assert!(counts.iter().all(|&n| n > 400), "{out}");
}

/// Puts `process` under a Job that lets each process commit `bytes`. It is closed with the test.
fn bound_commit(process: &std::process::Child, bytes: usize) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    // SAFETY: plain data of the size passed and valid handles.
    unsafe {
        let mut l: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        l.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        l.ProcessMemoryLimit = bytes;
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let size = size_of_val(&l) as u32;
        let info = (&raw const l).cast();
        assert!(SetInformationJobObject(job, JobObjectExtendedLimitInformation, info, size) != 0);
        assert!(AssignProcessToJobObject(job, process.as_raw_handle().cast()) != 0);
    }
}

/// 24 GB of stacks, of which next to nothing is touched, where Windows lets the process commit 4.
#[test]
fn threads_have_stacks_larger_than_what_may_be_committed() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/manythreads"))
        .args(["3000", "8192"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
    bound_commit(&child, 4 << 30);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().expect("piped"), &mut text)
        .expect("its output");
    assert!(child.wait().expect("its end").success(), "{text}");
    assert!(text.starts_with("threads=3000 error=none"), "{text}");
}

/// Linux charges the stacks and the arenas of an allocator for what is touched, not for their
/// size: 1024 stacks of 8 MB fit in a small container.
#[test]
fn threads_fit_under_a_memory_limit() {
    let Some((root, home)) = image("memory", "manythreads") else {
        return;
    };
    for limit in ["1536m", "256m"] {
        for args in [&["1024", "8192"][..], &["128", "8192", "arena"]] {
            let mut all = vec!["run", "--rm", "-m", limit, "p:1"];
            all.extend(args);
            let o = elfo(&home, &all);
            assert!(o.status.success(), "{limit} {args:?}: {}", describe(&o));
            let out = String::from_utf8_lossy(&o.stdout).to_string();
            let each = out
                .split("kb_each=")
                .nth(1)
                .and_then(|t| t.split(' ').next())
                .and_then(|t| t.parse::<u64>().ok())
                .expect("the charge of each thread");
            assert!((1..100).contains(&each), "{out}");
        }
    }
    // What is mapped to be written and never is does not count either, however much it is.
    for limit in [&[][..], &["-m", "256m"]] {
        let mut all = vec!["run", "--rm"];
        all.extend(limit);
        all.extend(["p:1", "map", "200"]);
        let o = elfo(&home, &all);
        assert!(o.status.success(), "{limit:?}: {}", describe(&o));
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// `--pids-limit` counts threads, as Linux's pids cgroup does.
#[test]
fn the_pids_limit_counts_threads() {
    let Some((root, home)) = image("pids", "manythreads") else {
        return;
    };
    let o = elfo(
        &home,
        &["run", "--rm", "--pids-limit", "16", "p:1", "tasks", "16"],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            "max=16 start=1",
            "threads=15 error=Resource temporarily unavailable current=16",
            "fork=Resource temporarily unavailable events=2",
            "joined=1 peak=16",
            "with_child=7",
            "threads=9",
            "child_killed=1",
            "after_exec=1",
        ],
        "{}",
        describe(&o)
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Everything that counts processors gives those the container runs on, and io_uring is refused
/// as by Docker's seccomp profile, without a word.
#[test]
fn processors_are_counted_the_same_everywhere() {
    let Some((root, home)) = image("cpucount", "cpucount") else {
        return;
    };
    let ask = |flags: &[&str]| {
        let mut all = vec!["run", "--rm"];
        all.extend(flags);
        all.push("p:1");
        let o = elfo(&home, &all);
        assert!(o.status.success(), "{flags:?}: {}", describe(&o));
        assert!(o.stderr.is_empty(), "{flags:?}: {}", describe(&o));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    let machine = std::thread::available_parallelism().map_or(1, |n| n.get());
    let expected = |list: &str, n: usize, max: &str| {
        format!(
            "set=0 affinity={n} sysconf={n} cpuinfo={n} stat={n} online={list} cgroup={list} \
             max={max} uring=EPERM,EPERM,EPERM,"
        )
    };
    // The first two belong to Windows, unless there are too few.
    if (5..=64).contains(&machine) {
        let (n, all) = (machine - 2, format!("2-{}", machine - 1));
        assert_eq!(ask(&[]), expected(&all, n, "max 100000"));
        // A quota is not a set: the others are still counted, and it is of the whole machine.
        let quota = ask(&["--cpus", "2"]);
        assert!(quota.contains(&format!(" sysconf={n} ")), "{quota}");
        let max: u64 = quota
            .split("max=")
            .nth(1)
            .and_then(|t| t.split(' ').next())
            .and_then(|t| t.parse().ok())
            .expect("the quota");
        assert!((195_000..=205_000).contains(&max), "{quota}");
        assert_eq!(
            ask(&["--cpuset-cpus", "1-3"]),
            expected("2-3", 2, "max 100000")
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The memory of the machine, in MiB.
fn machine_memory() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: the struct carries its size.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        assert!(GlobalMemoryStatusEx(&mut m) != 0);
        m.ullTotalPhys >> 20
    }
}

/// Buffers of system calls, signal stacks and thread stacks in memory never touched before, both
/// committed whole and, when it is more than a process may commit, only as it is touched.
#[test]
fn memory_never_touched_reaches_the_kernel() {
    let Some((root, home)) = image("untouched", "untouched") else {
        return;
    };
    for size in ["64".to_string(), (machine_memory() * 3 / 4).to_string()] {
        for limit in [&[][..], &["-m", "1g"]] {
            for file in ["", "/file"] {
                let mut all = vec!["run", "--rm"];
                all.extend(limit);
                all.extend(["p:1", file, &size]);
                let o = elfo(&home, &all);
                assert_eq!(
                    String::from_utf8_lossy(&o.stdout),
                    "parent 0\nchild 0\nstatus 0, parent's 1\n",
                    "{size} {limit:?} {file:?}: {}",
                    describe(&o)
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}
