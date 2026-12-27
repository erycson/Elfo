<p align="center">
  <img src="docs/assets/logo.svg" alt="Elfo logo" width="96" height="96">
</p>

<h1 align="center">Elfo</h1>

<p align="center"><b>Run Linux x86-64 binaries and Docker images on Windows, without a VM or WSL.</b></p>

<p align="center">
  <a href="https://erycson.github.io/Elfo/">Website</a> |
  <a href="#performance">Benchmarks</a> |
  <a href="https://erycson.github.io/Elfo/en/">Documentation</a> |
  <a href="https://erycson.github.io/Elfo/en/how-it-works/">Architecture</a> |
  <a href="https://github.com/erycson/Elfo/releases">Releases</a>
</p>

<p align="center">
  <a href="https://github.com/erycson/Elfo/releases"><img src="https://img.shields.io/github/v/release/erycson/Elfo?include_prereleases&sort=semver" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/status-alpha-orange" alt="Status: alpha">
  <a href="https://deps.rs/repo/github/erycson/Elfo"><img src="https://deps.rs/repo/github/erycson/Elfo/status.svg" alt="Dependency status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20x64-0078d4" alt="Platform: Windows x64">
  <img src="https://img.shields.io/badge/rust-1.89%2B-dea584" alt="Rust 1.89 or later">
  <a href="https://www.conventionalcommits.org/en/v1.0.0/"><img src="https://img.shields.io/badge/Conventional%20Commits-1.0.0-fe5196" alt="Conventional Commits 1.0.0"></a>
</p>

Elfo is a loader written in Rust. It maps an unmodified Linux ELF into a Windows process, lets the code run natively on the CPU, intercepts its system calls and translates them to Windows. What Windows does not have (`mmap` semantics, `/proc`, `fork`, signals, Unix permissions, pseudo-terminals and more) is simulated by the loader. On top of that it offers light containers with a Docker-compatible command line and Compose support.

```powershell
elfo run --rm alpine uname -a
# Linux d3f7b2f9fa0b 6.1.0-elfo #1 elfo x86_64 Linux
```

## Linux desktop and graphical programs

`elfo run --gui` shows Linux programs, Wayland or X11, as native Windows windows, with keyboard, mouse and clipboard. Whole desktops run too: this is XFCE of Alpine, in a container. No VNC, no X server to install and no virtual machine, because Elfo speaks both protocols itself.

![XFCE of Alpine running in an Elfo container on Windows](docs/assets/xfce.jpg)

Save this as `Dockerfile`:

```dockerfile
FROM alpine:3.22
RUN apk add --no-cache xfce4 xfce4-terminal dbus dbus-x11 font-dejavu adwaita-icon-theme
RUN dbus-uuidgen --ensure=/etc/machine-id
ENV XDG_SESSION_TYPE=x11
CMD ["dbus-launch", "--exit-with-session", "startxfce4"]
```

```powershell
elfo build -t my-desktop .
```

```powershell
elfo run --rm --gui my-desktop
```

GTK 3, GTK 4, Qt 5 and Qt 6 programs have been run this way. With `--gpus all` they draw with the graphics card, through Vulkan and OpenGL. Details in [Graphical programs](docs/content/en/08-containers.md#graphical-programs) and [Graphics card](docs/content/en/08-containers.md#graphics-card).

## Quick start

Requirements: Windows 10 1803 or later (developed and tested on Windows 11), 64-bit, and Rust 1.89 or later.

Published versions are on the [Releases page](https://github.com/erycson/Elfo/releases) (`elfo.exe`, or a zip). To build from source:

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
- **Docker workflow:** `run`, `exec`, `attach`, `logs`, `ps`, `stats`, `cp`, `commit`, `build` (Dockerfile), `pull`, `push`, `save`, `load`, volumes, networks, port publishing, health checks and restart policies.
- **Compose:** projects, `depends_on`, profiles, networks, volumes and `develop.watch`.
- **Docker API:** `elfo api` lets the `docker` CLI, `docker compose` and SDKs use Elfo, and containers can get the socket.
- **Isolation and limits:** a less privileged AppContainer (LPAC; `--isolation compat` for the ordinary one) and Job Objects, with memory, CPU and process limits; volumes opened directly through per-volume permissions.
- **Graphical programs:** `run --gui`, up to whole desktops (see above).
- **Sound:** a built-in PulseAudio server plays through Windows with `--gui`; `--device /dev/snd` adds the microphone and the ALSA devices of a sound card, for programs that only speak ALSA, with MIDI over the Windows MIDI devices.
- **Game controllers:** `--device /dev/input` hands the game controllers of Windows to the container: XInput pads and any other HID joystick, with hotplug and rumble, and the motion sensors, touchpad, lights and battery of PlayStation and Switch controllers.
- **Graphics card:** `--gpus all` runs Vulkan and OpenGL on the card of Windows, and CUDA (including PyTorch, in glibc images with WSL installed), NVML and `nvidia-smi` on an NVIDIA one.

## How it works

1. The ELF segments are mapped at the addresses Linux would use.
2. `syscall` instructions are patched to call the loader (a jump to a trampoline, or `int3` handled by a vectored exception handler). Only bytes proven to be instructions are changed; what cannot be proven from the file is proven when the program gets there.
3. Each call is served by Windows: NT native APIs where they are faster, Win32 and Winsock elsewhere.
4. `fork` uses the NT process clone, `execve` replaces the program inside the same process, and memory mappings are NT sections.

## Performance

One PC (Intel Core i9-13900K, 64 GB, Windows 11), same images, 1 CPU and 2 GiB per container, median of 5 rounds. Docker is Docker Desktop on WSL2. The database clients (`redis-benchmark`, `pgbench`, `mysql`) run inside the container.

| Test | Elfo | Docker |
| --- | ---: | ---: |
| Start a container (`run --rm alpine true`) | 90 ms | 133 ms |
| SHA-256 of 1 GB | 3.00 s | 3.21 s |
| Write 512 MB to a volume, with fsync | 0.25 s | 0.20 s |
| MySQL: insert 300,000 rows | 1.61 s | 1.29 s |
| PostgreSQL: pgbench transactions per second | 2,080 | 2,570 |
| Redis: `SET` per second | 175,000 | 124,000 |
| 500 new processes | 1.44 s | 0.15 s |
| Create 2,000 small files in a volume | 0.46 s | 0.03 s |
| Redis memory at rest | 28 MiB | 7.7 MiB |

In short: plain CPU work is on par, and starting containers and Redis requests are faster. Creating processes and many small files are clearly slower, largely because of what the Windows kernel charges for them, and PostgreSQL and memory use are behind too.

## Limitations

- Only part of the Linux system call surface is implemented. A program that needs a missing call will fail.
- The isolation is an AppContainer, not a virtual machine. **Do not use Elfo to run hostile code.**
- There is no Linux kernel: no kernel modules, raw devices or privileged networking.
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

Commits follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/) and versions follow [SemVer](https://semver.org/); pushing a tag `v*` publishes a release (GitHub Actions).

## License

[MIT](LICENSE)
