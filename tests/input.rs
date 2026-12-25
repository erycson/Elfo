//! Game controllers: `--device /dev/input` gives the container evdev and joydev devices (a made-up
//! one, plugged by a file, with `ELFO_GAMEPAD_TEST`).

mod common;

use common::{InTime, describe, fixture};
use std::path::PathBuf;
use std::process::Command;

#[test]
fn a_controller_is_read_and_rumbled() {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("skipping: run fixtures/alpine/fetch.ps1");
        return;
    }
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-input-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    std::fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    std::fs::copy(fixture("musl/gamepad"), tmp.join("rootfs/bin/gamepad")).unwrap();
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
    std::fs::create_dir(tmp.join("pad")).unwrap();
    std::fs::write(tmp.join("pad/mask"), "1").unwrap();
    let run = |devices: &str| {
        let compose = tmp.join("run.yml");
        std::fs::write(
            &compose,
            format!("services:\n  app:\n    image: app.tar\n{devices}"),
        )
        .unwrap();
        Command::new(loader)
            .env("ELFO_GAMEPAD_TEST", tmp.join("pad/mask"))
            .args(["run", "-f"])
            .arg(&compose)
            .args([
                "sh",
                "-c",
                "/bin/gamepad; echo st=$? $SDL_JOYSTICK_DISABLE_UDEV",
            ])
            .output_in_time()
            .unwrap()
    };
    let r = run("    devices: [/dev/input]\n    volumes: [./pad:/pad]\n");
    let text = String::from_utf8_lossy(&r.stdout).replace('\r', "");
    let expected = "node event0\n\
        node js0\n\
        char 1 13:64\n\
        name 1 [Microsoft X-Box 360 pad] 045e:028e\n\
        bits 1 1 1 0 1\n\
        abs 1000 -32768 32767\n\
        held 1\n\
        event 1 304 1\n\
        event 3 0 1000\n\
        effect 0 0\n\
        play 24\n\
        event 3 5 128\n\
        event 3 5 0\n\
        remove 0\n\
        empty 1\n\
        ff 16 1 1 1 1\n\
        sine 0 0\n\
        event 3 5 128\n\
        other -1 13\n\
        event 3 5 0\n\
        event 1 304 1\n\
        event 3 0 1000\n\
        js 13:0 20100 8 11 [Microsoft X-Box 360 pad]\n\
        maps 0 17 130 13e\n\
        init 19 1 878\n\
        corr 1 -128 128 16513\n\
        removed event0\n\
        removed js0\n\
        unplugged 1 1 1\n\
        missing 1\n\
        added event0\n\
        added js0\n\
        back 1 1\n\
        st=0 1\n";
    assert_eq!(text, expected, "{}", describe(&r));

    // A joystick XInput does not know, as `hid-input` reports it.
    std::fs::write(tmp.join("pad/mask"), "16").unwrap();
    let compose = tmp.join("run.yml");
    std::fs::write(
        &compose,
        "services:\n  app:\n    image: app.tar\n    devices: [/dev/input]\n",
    )
    .unwrap();
    let r = Command::new(loader)
        .env("ELFO_GAMEPAD_TEST", tmp.join("pad/mask"))
        .args(["run", "-f"])
        .arg(&compose)
        .args(["sh", "-c", "/bin/gamepad stick"])
        .output_in_time()
        .unwrap();
    let text = String::from_utf8_lossy(&r.stdout).replace('\r', "");
    let expected = "name [Elfo Stick] 1234:5678\n\
        bits 1 0 1 1 1\n\
        hat -1 -1 1\n\
        abs 1023 0 1023 3 63\n\
        js 5 18 1 32767\n";
    assert_eq!(text, expected, "{}", describe(&r));

    // A DualSense has devices for its motion sensors and touchpad, LEDs and a battery.
    for privileged in [false, true] {
        std::fs::write(tmp.join("pad/mask"), "32").unwrap();
        std::fs::write(
            &compose,
            format!(
                "services:\n  app:\n    image: app.tar\n    devices: [/dev/input]\n    \
                 volumes: [./pad:/pad]\n    privileged: {privileged}\n"
            ),
        )
        .unwrap();
        let r = Command::new(loader)
            .env("ELFO_GAMEPAD_TEST", tmp.join("pad/mask"))
            .args(["run", "-f"])
            .arg(&compose)
            .args(["sh", "-c", "/bin/gamepad sony"])
            .output_in_time()
            .unwrap();
        let text = String::from_utf8_lossy(&r.stdout).replace('\r', "");
        let battery = "ps-controller-battery-aa:bb:cc:dd:ee:ff";
        let written = if privileged {
            "write 1\n10 20 30\nwrite 1\n1\n"
        } else {
            "write 30\n0 0 0\nwrite 30\n0\n"
        };
        let expected = format!(
            "/dev/input: event0 event1 event2 js0\n\
             [Elfo DualSense] aa:bb:cc:dd:ee:ff 0 8111\n\
             [Elfo DualSense Motion Sensors] aa:bb:cc:dd:ee:ff 40 8111\n\
             [Elfo DualSense Touchpad] aa:bb:cc:dd:ee:ff 5 8111\n\
             motion 1 4000 8192 8192 62913 1024\n\
             surface 1919\n\
             event 3 57 0\n\
             event 3 53 400\n\
             event 3 54 300\n\
             event 1 272 1\n\
             event 1 325 1\n\
             event 1 330 1\n\
             event 3 0 400\n\
             event 3 1 300\n\
             slots 0 -1\n\
             event 3 57 -1\n\
             event 1 272 0\n\
             event 1 325 0\n\
             event 1 330 0\n\
             /sys/class/leds: input0:rgb:indicator input0:white:player-1 input0:white:player-2 \
             input0:white:player-3 input0:white:player-4 input0:white:player-5\n\
             /sys/class/power_supply: {battery}\n\
             75\n\
             Discharging\n\
             40\n\
             KEYS\n\
             1\n\
             red green blue\n\
             {written}"
        );
        // The keys of a DualSense: the buttons from BTN_SOUTH on.
        let expected = expected.replace("KEYS", "7fdb000000000000 0 0 0 0");
        assert_eq!(text, expected, "{}", describe(&r));
    }

    let r = run("");
    let text = String::from_utf8_lossy(&r.stdout);
    assert!(text.contains("no devices 1"), "{}", describe(&r));
    let _ = std::fs::remove_dir_all(&tmp);
}
