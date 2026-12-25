//! Guest file and system operations, on disk and on the RAM temp FS.

mod common;
use common::{InTime, describe, fixture, run_loader};
use std::path::{Path, PathBuf};

fn root_new(name: &str) -> PathBuf {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    std::fs::create_dir_all(root.join("work")).expect("create the test root");
    root
}

fn run(root: &Path, dir: &str) {
    let root = root.to_str().expect("temporary path in UTF-8");
    let out = run_loader(
        &fixture("musl/files"),
        &[dir],
        &[("ELFO_ROOT", root), ("ELFO_TMPFS", "/ram")],
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "end 0\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn operations_on_disk() {
    let root = root_new("disk");
    run(&root, "/work");
    let leftovers = std::fs::read_dir(root.join("work"))
        .expect("read the work directory")
        .count();
    std::fs::remove_dir_all(&root).expect("clean up the test root");
    assert_eq!(leftovers, 0);
}

#[test]
fn operations_in_ram() {
    let root = root_new("ram");
    run(&root, "/ram");
    std::fs::remove_dir_all(&root).expect("clean up the test root");
}

/// What glibc and musl do for `fchmodat(AT_SYMLINK_NOFOLLOW)`: O_PATH, then /proc/self/fd/N.
#[test]
fn changes_through_o_path_descriptors() {
    let root = root_new("pathfd");
    let env = [
        ("ELFO_ROOT", root.to_str().expect("UTF-8")),
        ("ELFO_TMPFS", "/ram"),
    ];
    for dir in ["/work", "/ram"] {
        let out = run_loader(&fixture("musl/pathfd"), &[dir], &env);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "end 0\n",
            "{dir}: {}",
            describe(&out)
        );
    }
    std::fs::remove_dir_all(&root).expect("clean up the test root");
}

/// The same in the mounts of a container: the image's layer, a bind mount, an anonymous and a
/// named volume, and a tmpfs.
#[test]
fn changes_through_o_path_descriptors_in_a_container() {
    in_every_mount("pathfd", "end 0\n");
}

/// A regular file in the middle of a path, or followed by "/", "." or "..", is ENOTDIR.
#[test]
fn a_file_is_not_a_directory() {
    let root = root_new("notdir");
    let env = [
        ("ELFO_ROOT", root.to_str().expect("UTF-8")),
        ("ELFO_TMPFS", "/ram"),
    ];
    for dir in ["/work", "/ram"] {
        let out = run_loader(&fixture("musl/notdir"), &[dir], &env);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "notdir ok\n",
            "{dir}: {}",
            describe(&out)
        );
    }
    std::fs::remove_dir_all(&root).expect("clean up the test root");
}

#[test]
fn a_file_is_not_a_directory_in_a_container() {
    in_every_mount("notdir", "notdir ok\n");
}

/// /proc/<pid>/root and cwd lead on to the files under them.
#[test]
fn paths_through_the_root_and_cwd_of_proc() {
    let root = root_new("procroot");
    let env = [
        ("ELFO_ROOT", root.to_str().expect("UTF-8")),
        ("ELFO_TMPFS", "/ram"),
    ];
    for dir in ["/work", "/ram"] {
        let out = run_loader(&fixture("musl/procroot"), &[dir], &env);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "procroot ok\n",
            "{dir}: {}",
            describe(&out)
        );
    }
    std::fs::remove_dir_all(&root).expect("clean up the test root");
}

#[test]
fn paths_through_the_root_and_cwd_of_proc_in_a_container() {
    in_every_mount("procroot", "procroot ok\n");
}

/// linkat of a symbolic link gives the link a second name, not the file it leads to.
#[test]
fn hard_links_to_symbolic_links() {
    let root = root_new("linksym");
    let env = [
        ("ELFO_ROOT", root.to_str().expect("UTF-8")),
        ("ELFO_TMPFS", "/ram"),
    ];
    for dir in ["/work", "/ram"] {
        let out = run_loader(&fixture("musl/linksym"), &[dir], &env);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "linksym ok\n",
            "{dir}: {}",
            describe(&out)
        );
    }
    std::fs::remove_dir_all(&root).expect("clean up the test root");
}

#[test]
fn hard_links_to_symbolic_links_in_a_container() {
    in_every_mount("linksym", "linksym ok\n");
}

/// linkat(fd, "") without CAP_DAC_READ_SEARCH takes only the credentials that opened the file.
#[test]
fn naming_a_descriptor_takes_the_credentials_that_opened_it() {
    in_every_mount("linkcred", "linkcred ok\n");
}

/// fchmod, the /proc link and AT_EMPTY_PATH reach the file of the descriptor after its name was
/// given to another one, by this process or by another.
#[test]
fn a_descriptor_follows_its_file_and_not_the_name() {
    in_every_mount("fdfollow", "fdfollow ok\n");
}

/// A descriptor of a directory and the current directory stay with it when it, or a directory
/// above it, is renamed, by this process or by another; a removed one takes nothing from what
/// gets its name.
#[test]
fn a_descriptor_of_a_directory_follows_it_and_not_the_name() {
    in_every_mount("dirfollow", "dirfollow ok\n");
}

/// A user other than root needs w and x on the folder for every call that makes a name.
#[test]
fn making_a_name_takes_the_right_to_write_in_its_folder() {
    in_every_mount("newnames", "newnames ok\n");
}

/// fs.protected_hardlinks, protected_symlinks, protected_fifos and protected_regular.
#[test]
fn the_protections_of_links_and_sticky_folders_apply() {
    in_every_mount("protected", "protected ok\n");
}

/// "missing/..", a "/" at the end of a name, and "." or ".." as the one to remove or rename.
#[test]
fn a_slash_or_a_dot_at_the_end_of_a_name_means_what_it_does_on_linux() {
    in_every_mount("slashes", "slashes ok\n");
}

/// F_GETFL of an open file has O_LARGEFILE, as on x86-64.
#[test]
fn f_getfl_reports_o_largefile() {
    in_every_mount("largefile", "largefile ok\n");
}

/// `..` leaves the directory that the name before it led to, through a link or not, and directories
/// open and list as such.
#[test]
fn the_way_up_is_from_where_a_name_led() {
    in_every_mount("wayup", "wayup ok\n");
}

/// What another process cuts from a mapped file, and writes again, is seen in the mapping.
#[test]
fn a_mapping_shows_what_others_cut() {
    in_every_mount("cutmap", "cutmap ok\n");
}

/// Runs the fixture `program DIR` with DIR in each kind of mount of a container.
fn in_every_mount(program: &str, expected: &str) {
    in_mounts(program, expected, &[]);
}

/// The same with these variables for the loader. Returns what each run wrote to stderr.
fn in_mounts(program: &str, expected: &str, env: &[(&str, &str)]) -> Vec<String> {
    let root = root_new(&format!("{program}-mounts"));
    let (home, ctx, bind) = (root.join("home"), root.join("ctx"), root.join("bind"));
    for dir in [&home, &ctx, &bind] {
        std::fs::create_dir_all(dir).expect("create the test folders");
    }
    std::fs::copy(fixture(&format!("musl/{program}")), ctx.join("program"))
        .expect("copy the fixture");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY program /program\nCOPY program /work/.keep/program\n",
    )
    .expect("write the Dockerfile");
    let elfo = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", &home)
            .envs(env.iter().copied())
            .stdin(std::process::Stdio::null())
            .output_in_time()
            .expect("could not run the loader")
    };
    let out = elfo(&["build", "-t", "program:1", ctx.to_str().expect("UTF-8")]);
    assert!(out.status.success(), "{}", describe(&out));
    let bind = format!("{}:/bind", bind.to_str().expect("UTF-8"));
    let mut said = Vec::new();
    for (dir, mount) in [
        ("/work", None),
        ("/bind", Some(["-v", &bind])),
        ("/anonymous", Some(["-v", "/anonymous"])),
        ("/named", Some(["-v", "data:/named"])),
        ("/ram", Some(["--tmpfs", "/ram"])),
    ] {
        let mut args = vec!["run", "--rm"];
        args.extend(mount.into_iter().flatten());
        args.extend(["program:1", "/program", dir]);
        let out = elfo(&args);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected,
            "{dir}: {}",
            describe(&out)
        );
        said.push(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    std::fs::remove_dir_all(&root).expect("clean up the test root");
    said
}

#[test]
fn a_file_without_a_name_is_in_no_listing() {
    let traces = in_mounts("unlisted", "unlisted ok\n", &[("LOADER_TRACE", "calls")]);
    // The guest lists the folders itself: 10 is that request to the loader outside the sandbox.
    for trace in traces {
        assert!(trace.contains(" syscall 217: "), "{trace}");
        assert!(!trace.contains(" broker request 10: "), "{trace}");
    }
}

#[test]
fn a_listing_has_the_numbers_of_stat() {
    in_every_mount("numbers", "numbers ok\n");
}

#[test]
fn a_directory_is_read_again_after_a_rewind() {
    in_every_mount("rewound", "rewound ok\n");
}

/// What a program of Windows makes in a folder that was still for long shows after a rewind too.
#[test]
fn a_rewind_shows_what_windows_made() {
    use std::io::{BufRead, Write};
    let root = root_new("rewound-by-windows");
    let dir = root.join("dir");
    std::fs::create_dir_all(&dir).expect("create the test folder");
    std::fs::write(dir.join("one"), "").expect("write a file");
    // Past the time in which a listing is not kept at all.
    std::thread::sleep(std::time::Duration::from_millis(2500));
    let mut guest = std::process::Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/rewound"))
        .args(["/dir", "-"])
        .env("ELFO_ROOT", &root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("could not run the loader");
    let mut input = guest.stdin.take().expect("piped");
    let mut lines = std::io::BufReader::new(guest.stdout.take().expect("piped")).lines();
    let mut next = || lines.next().expect("a line").expect("text");
    assert_eq!(next(), "[one]");
    let mut again = |expected: &str| {
        input.write_all(b"again\n").expect("ask for a listing");
        assert_eq!(next(), expected);
    };
    again("[one]");
    std::fs::write(dir.join("two"), "").expect("write a file");
    again("[one two]");
    std::fs::rename(dir.join("one"), dir.join("three")).expect("rename a file");
    again("[three two]");
    std::fs::remove_file(dir.join("two")).expect("remove a file");
    again("[three]");
    drop(input);
    assert!(guest.wait().expect("the end of the loader").success());
    std::fs::remove_dir_all(&root).expect("clean up the test root");
}
