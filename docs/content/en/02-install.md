---
title: Install
section: Getting started
---

# Install

There is no installer. Published versions are on the [Releases page](https://github.com/erycson/Elfo/releases) (`elfo.exe`, or a zip, with SHA-256 sums); to build from source, see below.

## Requirements

- A 64-bit Windows host: Windows 10 1803 or later (developed and tested on Windows 11). The memory manager uses NT memory placeholders, which appeared in that version.
- Rust 1.89 or later (edition 2024).
- Optional, for the test fixtures: Python with the `ziglang` package, and network access to download Alpine packages.

## Build from source

The Cargo package is named `elfo`, and the binary is `elfo.exe`.

```powershell
git clone https://github.com/erycson/Elfo
cd Elfo
cargo build --release
```

The result is `target\release\elfo.exe`. Copy it anywhere or add its folder to `PATH`. The rest of this documentation writes `elfo` for this executable.

The crate depends on `camellia`, `flate2`, `iced-x86`, `num-bigint`, `p12-keystore`, `png`, `ring`, `rustls`, `rustls-webpki`, `ruzstd`, `saphyr`, `saphyr-parser`, `serde_json`, `tar`, `windows-sys` and `x11rb-protocol`. Cargo downloads them.

Elfo is released under the MIT license (see the `LICENSE` file).

## Test fixtures

The test suite runs real Linux binaries. Two kinds of fixtures exist.

### Programs compiled from C

Small C programs live in `fixtures\musl` (static, linked against musl) and `fixtures\nolibc` (freestanding, no libc). They are compiled with Zig acting as a C cross-compiler for the target `x86_64-linux-musl`. There is no `gcc` or `clang` requirement.

```powershell
python -m pip install ziglang
.\fixtures\build.ps1
```

The script compiles each `.c` file in place and prints the size of each result.

### Alpine binaries

BusyBox, musl, PHP and Python come from Alpine Linux v3.21. They are downloaded on demand and are not committed to git.

```powershell
.\fixtures\alpine\fetch.ps1        # static busybox
.\fixtures\alpine-dyn\fetch.ps1    # dynamic busybox and ld-musl
python fixtures\alpine-php\fetch.py
python fixtures\alpine-py\fetch.py
```

Tests that need these binaries are skipped, with a message, when the files are missing.

## Verify the installation

Run a static binary from the fixtures:

```powershell
.\target\release\elfo.exe fixtures\alpine\busybox echo hi world
```

Expected output:

```text
hi world
```

Run the test suite and the lint check:

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```

`elfo --help` lists the commands, `elfo COMMAND --help` shows its usage and options and `elfo --version` prints the version, as with Docker.

!!! note "Git Bash"
    In Git Bash, set `MSYS_NO_PATHCONV=1` when you pass arguments that start with `/`. Otherwise the shell rewrites them into Windows paths. See [Troubleshooting](troubleshooting.md).
