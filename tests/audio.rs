//! Sound of a container with `--device /dev/snd`: the PulseAudio server, on virtual devices
//! only, and the ALSA devices, on made-up ones (`ELFO_AUDIO_TEST`). Nothing is heard or
//! recorded on Windows.

mod common;

use common::{InTime, describe, fixture};
use std::path::PathBuf;
use std::process::Command;

/// Runs the fixture `name` in a container with `--device /dev/snd`; its output.
fn run(name: &str, env: &[(&str, &std::path::Path)]) -> Option<(PathBuf, String, String)> {
    run_with(name, name, env, &[], "")
}

/// Runs the fixture `name` with `files` (of the fixtures, and where they go) in its image too.
/// `case` tells apart the runs of one fixture.
fn run_with(
    case: &str,
    name: &str,
    env: &[(&str, &std::path::Path)],
    files: &[(&str, &str)],
    arguments: &str,
) -> Option<(PathBuf, String, String)> {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("skipping: run fixtures/alpine/fetch.ps1");
        return None;
    }
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-audio-{case}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    std::fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    std::fs::copy(
        fixture(&format!("musl/{name}")),
        tmp.join("rootfs/bin").join(name),
    )
    .unwrap();
    for (from, to) in files {
        let to = tmp.join("rootfs").join(to);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(fixture(from), to).unwrap();
    }
    std::fs::write(
        tmp.join("build.yml"),
        "services:\n  app:\n    entrypoint: /bin/busybox\n",
    )
    .unwrap();
    let loader = env!("CARGO_BIN_EXE_elfo");
    let b = Command::new(loader)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output_in_time()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let compose = tmp.join("run.yml");
    std::fs::write(
        &compose,
        // Privileged shows /proc/asound, which Docker hides.
        format!(
            "services:\n  app:\n    image: app.tar\n    devices: [/dev/snd]\n    privileged: {}\n",
            name == "midi"
        ),
    )
    .unwrap();
    let env = env.iter().map(|(k, v)| (*k, tmp.join(v)));
    let r = Command::new(loader)
        .args(["run", "-f"])
        .arg(&compose)
        .args(["sh", "-c", &format!("/bin/{name} {arguments}")])
        .envs(env)
        .output_in_time()
        .unwrap();
    let text = String::from_utf8_lossy(&r.stdout).replace('\r', "");
    let all = describe(&r);
    Some((tmp, text, all))
}

#[test]
fn modules_samples_monitors_and_shared_memory() {
    let Some((tmp, text, all)) = run("pulse", &[]) else {
        return;
    };
    assert_eq!(
        text, "memfd 1\nreleased 1\nheard 1\nalone 1\nmoved 1\nsimple 1\ndone\n",
        "{all}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn alsa_devices_play_record_and_mix() {
    let out = std::path::Path::new("played.f32");
    let Some((tmp, text, all)) = run("alsa", &[("ELFO_AUDIO_TEST", out)]) else {
        return;
    };
    assert_eq!(
        text,
        "node 116:16 1 660 0:29\nsysfs 116:24\nproc 1\n\
         card Elfo USB-Audio\nelements 4 Master Playback Volume\nvolume 50 of 100\n\
         now 30, told about Master Playback Volume\ndecibels -5000 50\n\
         played 9600, state 1\nunderrun 1 4\nfull 1\nmapped 2400\nrecorded 4800 1\n\
         opener 1 1 1 1\nlinked 1 1 1, rewound 3000\npassed 1 480\ntimer 10000000 1\ndone\n",
        "{all}"
    );
    // What reached the device: the tone, the period of the underrun, then the mapped ring.
    let played = std::fs::read(tmp.join(out)).unwrap();
    let samples = played
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b));
    let count = |level: f32| samples.clone().filter(|&s| s == level).count();
    assert!(count(0.125) >= (9600 + 480) * 2, "{}", count(0.125));
    assert_eq!(count(0.25), 2400 * 2);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn midi_through_the_sequencer_and_the_raw_device() {
    let out = std::path::Path::new("played.f32");
    let Some((tmp, text, all)) = run("midi", &[("ELFO_AUDIO_TEST", out)]) else {
        return;
    };
    assert_eq!(
        text,
        "node 116:1 660\nclients 1 0\nsubscribed 0 1\nlisted 15\nwrote 2\ngot 2 6 7 60\n\
         queue 1 1\nclosed 1\nraw Fake MIDI 1\nbusy 1\nback 3 1\nowner 1\nElfo Windows Audio\n\nOutput 0\n  Tx bytes     : 3\n\
         \x20 Owner PID    : #\n  Mode         : native\n  Buffer size  : 4096\n  Avail        : 4096\n\
         Input 0\n  Rx bytes     : 3\n  Owner PID    : #\n  Buffer size  : 4096\n  Avail        : 0\n\
         \x20 Overruns     : 0\ndone\n",
        "{all}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn ladspa_plugins_run_with_the_c_library_of_the_image() {
    let musl: &[(&str, &str)] = &[
        (
            "alpine-dyn/lib/ld-musl-x86_64.so.1",
            "lib/ld-musl-x86_64.so.1",
        ),
        ("ladspa/amp-musl.so", "usr/lib/ladspa/amp.so"),
    ];
    let glibc: &[(&str, &str)] = &[
        (
            "debian-dyn/ld-linux-x86-64.so.2",
            "lib64/ld-linux-x86-64.so.2",
        ),
        ("debian-dyn/libc.so.6", "lib/x86_64-linux-gnu/libc.so.6"),
        ("debian-dyn/libm.so.6", "lib/x86_64-linux-gnu/libm.so.6"),
        ("debian-dyn/libdl.so.2", "lib/x86_64-linux-gnu/libdl.so.2"),
        ("ladspa/amp-gnu.so", "usr/lib/ladspa/amp.so"),
    ];
    for (case, files) in [("ladspa-musl", musl), ("ladspa-glibc", glibc)] {
        if files.iter().any(|f| !fixture(f.0).exists()) {
            eprintln!("skipping {case}: run the fetch.ps1 of its libraries");
            continue;
        }
        let Some((tmp, text, all)) = run_with(case, "pulse", &[], files, "ladspa") else {
            return;
        };
        assert_eq!(text, "memfd 1\nladspa 1\n", "{case}: {all}");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

/// A PCM device sent to another container (`SCM_RIGHTS`) is used by one that was not given the
/// card, on the stream of the one that was.
#[test]
fn a_device_sent_to_another_container() {
    let alsa = fixture("musl/alsa");
    if !alsa.is_file() {
        return;
    }
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-audio-sent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (home, ctx, played) = (tmp.join("home"), tmp.join("ctx"), tmp.join("played.f32"));
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::copy(alsa, ctx.join("alsa")).unwrap();
    std::fs::write(ctx.join("Dockerfile"), "FROM scratch\nCOPY alsa /alsa\n").unwrap();
    let elfo = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elfo"));
        c.args(args)
            .env("ELFO_HOME", &home)
            .env("ELFO_AUDIO_TEST", &played)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        c
    };
    for args in [
        &["build", "-t", "snd:1", ctx.to_str().unwrap()][..],
        &["volume", "create", "meet"],
    ] {
        let o = elfo(args).output_in_time().unwrap();
        assert!(o.status.success(), "{}", describe(&o));
    }
    let meet = "meet:/meet";
    let taker = elfo(&["run", "--rm", "-v", meet, "snd:1", "/alsa", "take", "/meet"])
        .spawn_in_time()
        .unwrap();
    let gave = elfo(&[
        "run", "--rm", "--device", "/dev/snd", "-v", meet, "snd:1", "/alsa", "give", "/meet",
    ])
    .output_in_time()
    .unwrap();
    let took = taker.wait_with_output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&took.stdout),
        "took 1 1 1\n",
        "{} {}",
        describe(&took),
        describe(&gave)
    );
    assert_eq!(
        String::from_utf8_lossy(&gave.stdout),
        "gave 480\n",
        "{}",
        describe(&gave)
    );
    let played = std::fs::read(played).unwrap();
    let heard = played
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|b| f32::from_le_bytes(**b) == 0.25)
        .count();
    assert_eq!(heard, 480 * 2);
    let _ = std::fs::remove_dir_all(&tmp);
}
