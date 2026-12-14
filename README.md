# Elfo

**Run Linux x86-64 binaries and Docker images on Windows, without a VM or WSL.**

Elfo is a loader written in Rust. It maps an unmodified Linux ELF into a Windows process, lets the code run natively on the CPU, intercepts its system calls and translates them to Windows. What Windows does not have (`mmap` semantics, `/proc`, `fork`, signals, Unix permissions, pseudo-terminals and more) is simulated by the loader. On top of that it offers light containers with a Docker-compatible command line and Compose support.

```powershell
elfo run --rm alpine uname -a
# Linux d3f7b2f9fa0b 6.1.0-elfo #1 elfo x86_64 Linux
```

## Quick start

Requirements: Windows 10 1803 or later (developed and tested on Windows 11), 64-bit, and Rust 1.85 or later.

```powershell
git clone https://github.com/erycson/Elfo
cd Elfo
cargo build --release
```

The executable is `target\release\elfo.exe`. Put it on your `PATH` and use it like Docker:

```powershell
elfo run --rm -it alpine sh
elfo run -d -p 6379:6379 redis:alpine
elfo run -d -e POSTGRES_HOST_AUTH_METHOD=trust postgres:16
elfo ps
elfo compose up -d
```

Images are pulled from the registry when they are not stored yet. Data lives in `%USERPROFILE%\.elfo` (set `ELFO_HOME` to move it).

A Linux program can also be run directly, without an image:

```powershell
elfo .\busybox echo hi
```

## What works

- **Programs:** static and dynamic x86-64 ELF, built against musl or glibc. PostgreSQL 16, MySQL 8.4, Redis, Memcached and Alpine run from their official images.
- **Docker workflow:** `run`, `exec`, `logs`, `ps`, `stats`, `cp`, `commit`, `build` (Dockerfile), `pull`, `push`, `save`, `load`, volumes, networks, port publishing, health checks and restart policies.
- **Compose:** projects, `depends_on`, profiles, networks, volumes and `develop.watch`.
- **Isolation and limits:** Windows AppContainer and Job Objects, with memory, CPU and process limits; volumes opened directly through per-volume permissions.
- **Graphical programs:** `run --gui` shows Wayland and X11 programs as native Windows windows, with keyboard, mouse and clipboard. Whole desktops run too: XFCE, with its panel, menus and window manager. No VNC and no X server to install: Elfo speaks both protocols itself.

## How it works

1. The ELF segments are mapped at the addresses Linux would use.
2. Every `syscall` instruction is found by disassembly and patched to call the loader (a jump to a trampoline, or `int3` handled by a vectored exception handler).
3. Each call is served by Windows: NT native APIs where they are faster, Win32 and Winsock elsewhere.
4. `fork` uses the NT process clone, `execve` replaces the program inside the same process, and memory mappings are NT sections.

## Performance

One PC (Intel Core i9-13900K, 64 GB, Windows 11), same images, 1 CPU and 2 GiB per container, median of 5 rounds. Docker is Docker Desktop on WSL2.

| Test | Elfo | Docker |
| --- | ---: | ---: |
| Start a container (`run --rm alpine true`) | 50 ms | 132 ms |
| SHA-256 of 1 GB | 2.94 s | 3.22 s |
| Write 512 MB to a volume, with fsync | 0.24 s | 0.22 s |
| MySQL: insert 300,000 rows | 1.77 s | 1.31 s |
| PostgreSQL: pgbench transactions per second | 2,060 | 2,728 |
| Redis: `SET` per second | 67,000 | 127,000 |
| 500 new processes | 0.96 s | 0.13 s |
| Create 2,000 small files in a volume | 0.36 s | 0.02 s |
| Redis memory at rest | 32 MiB | 5.2 MiB |

In short: plain CPU work is on par and starting containers is faster, while creating processes, many small files and heavy loopback traffic are clearly slower, mostly because of what the Windows kernel charges for them.

## Limitations

- Only part of the Linux system call surface is implemented. A program that needs a missing call will fail.
- The isolation is an AppContainer, not a virtual machine. **Do not use Elfo to run hostile code.**
- There is no Linux kernel: no kernel modules, raw devices or privileged networking.
- There is no Docker Engine API socket. The commands are the loader's own.
- Only x86-64 Linux binaries on x86-64 Windows.

## Documentation

The documentation is published at <https://erycson.github.io/Elfo/>. Its sources are in [docs/content](docs/content), in [English](docs/content/en), [Português](docs/content/pt), [Español](docs/content/es) and [中文](docs/content/zh). To build it as a site:

```powershell
python -m pip install markdown
python docs/build.py
```

## Development

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```

The C test programs are compiled with Zig (`python -m pip install ziglang`, then `fixtures\build.ps1`). Tests that need Alpine binaries are skipped until you download them with the `fetch` scripts in `fixtures\`.

## License

[MIT](LICENSE)
