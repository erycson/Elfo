---
title: Development
section: Reference
---

# Development

## Build, test, lint

```powershell
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
```

`cargo clippy --all-targets -- -D warnings` must pass before a commit. Tests that need Alpine binaries are skipped when the binaries are missing (see [Install](install.md#test-fixtures)).

Some source files use CRLF line endings. Keep each file's line endings when you edit it with a script.

## Tests

Unit tests live next to the code. Integration tests live in `tests\`; they run the real `elfo` binary (`env!("CARGO_BIN_EXE_elfo")`) against fixtures and set `ELFO_HOME` to a temporary folder. Shared helpers are in `tests\common\mod.rs`: `fixture`, `run_loader` and `describe`.

Test files cover the main areas: `busybox`, `busybox_dyn`, `musl`, `nolibc`, `php`, `python`, `jit`, `junction`, `threads`, `signals`, `processes`, `tmpfork`, `pid`, `pty`, `terminal`, `run_flags`, `files`, `links`, `permissions`, `locks`, `fifo`, `inotify`, `sysv`, `scm`, `cache`, `cache_stores`, `cache_buildkit`, `overlay`, `chroot`, `network`, `network_if`, `ports`, `sandbox`, `image`, `images`, `registry`, `engine`, `compose`, `compose_keys`, `compose_project`, `health`, `resources`, `stores`, `proclinks`, `small_syscalls`, `personality`, `forkmany`, `forkcrowd`, `filerace`, `renames`, `ptrace`, `attach`, `memory_charge`, `commit_limit`, `jobs` and `cut`.

## Fixtures

| Folder | Content |
| --- | --- |
| `fixtures\musl` | C programs compiled static against musl |
| `fixtures\nolibc` | Freestanding C programs |
| `fixtures\alpine`, `alpine-dyn` | BusyBox (static and dynamic) from Alpine v3.21 |
| `fixtures\alpine-php`, `alpine-py` | PHP 8.3 and Python 3.12 with dependencies |

`fixtures\build.ps1` compiles the C programs with `python -m ziglang cc` for `x86_64-linux-musl`. The downloaded Alpine files are not committed.

## Repository layout

One line per module in `src\`.

| Module | Purpose |
| --- | --- |
| `afd` | Waiting on sockets through NTDLL's AFD poll |
| `alu` | x86 integer operations with flags, for `fs`-prefixed emulation |
| `api`, `api/*` | Docker Engine API server |
| `attach` | The clients of a container's input and output: `attach`, `run -t`, `start -a` and the API |
| `build_cache` | Results of `RUN` by content key, BuildKit's cache keys and records, `--cache-to`/`--cache-from` stores and pruning |
| `builder` | `docker build` options, contexts and outputs |
| `caps` | Linux capabilities of the container |
| `cli` | Translates `docker run` and `create` options into a Compose file |
| `compose` | Parses a one-service Compose manifest |
| `containers` | Container records, names and ids |
| `cred` | Guest user, group and permission checks |
| `dockerfile` | Dockerfile build engine |
| `elf`, `elf_image` | ELF headers; mapping of `PT_LOAD` segments |
| `engine` | Container commands (`stop`, `kill`, `logs`, ...) |
| `exec` | `execve` within the same process |
| `files`, `files/*` | File descriptor table; cache, disk, etc, fifo, inotify, locks, meta, netlink, objects, ops, overlay, permissions, pipe, pty, scm_rights, sigio, socket, wait |
| `fsemu` | Emulation of `fs`-prefixed instructions |
| `futex` | Futex wait queues |
| `health` | Health checks, restart policies and supervisor |
| `heap` | Memory of the loader itself, with a reserve for when Windows gives no more |
| `hostfs` | Host disk access and the file broker |
| `acl` | The permissions that let the guest open its volumes itself |
| `image` | OCI image read, build and run |
| `images` | Image commands over the store |
| `ipcns` | Shared IPC namespaces |
| `json` | Minimal JSON support |
| `layer` | Writable layer that outlives the container's process |
| `limits` | Resource limits without cgroups |
| `loader` | Load sequence and guest environment |
| `main` | Argument dispatch |
| `mem` | Access to guest memory |
| `mm` | Guest memory manager |
| `neighbors` | Cross-process views for truncation |
| `netns` | A container in the network namespace of another |
| `oom` | OOM killer of a container |
| `pidns` | Shared PID namespaces |
| `ports` | Port mapping and virtual addresses |
| `process` | `fork`, `clone`, wait and exit |
| `procfs` | Virtual `/proc` |
| `procs` | Container process tree helpers |
| `ptrace`, `ptrace/*` | `ptrace` and who may look into another process |
| `top` | The processes of a container as `ps` shows them, for `top` |
| `project` | Compose commands |
| `ram`, `ram/*` | RAM files (common, cursor, holder, space) |
| `registry` | WinHTTP pull, push, auth and search |
| `regs` | CPU context registers |
| `requests` | The `exec`, `cp` and `diff` control channel |
| `resolve` | Compose project loading |
| `resources` | Volumes, networks, system commands and events |
| `rewrite` | Proof of what is code, and patching of `syscall` |
| `sandbox` | Job Object and AppContainer |
| `salvage` | The writable layer of a container whose loader was killed |
| `scans` | Cache of disassembly results in shared memory |
| `section` | NT sections |
| `sha256` | SHA-256 through BCrypt |
| `shape` | The format of what different builds share in memory |
| `signals`, `signals/*` | Signals, delivery and clocks |
| `sites` | Table of rewritten sites |
| `stack` | Initial guest stack |
| `status` | Registry of running containers |
| `store` | `ELFO_HOME` store |
| `sys/*` | Syscall table: `aio`, `fs`, `info`, `io`, `misc`, `network`, `proc`, `wait` |
| `sysv` | SysV IPC |
| `tar` | Tar reading and writing |
| `template` | Subset of Go templates for `--format` |
| `threads` | Guest threads |
| `trace` | `LOADER_TRACE` logging |
| `tree` | Process-tree table |
| `tty` | Simulated terminal (`-t`) and line discipline |
| `veh` | Vectored exception handler |
| `yaml` | YAML value type over `saphyr` |

Other folders: `docs\` builds this site; `examples\` has an example program.

## Design rules

- Simulate internally what Windows lacks (mmap, `/proc`, fork, signals); let RAM control the simulation.
- Prefer NTDLL (`Nt*` calls, declared by hand) when it performs better than the Win32 layer.
- Send 1:1 operations straight to Windows.
- Finish each step with a test, a clippy pass and a commit.

### Memory shared between processes

Containers of two versions of Elfo may run at the same time. What they find in shared memory is checked when Elfo is compiled (`src\shape.rs`):

- Declare every structure that goes into a named section, or into the memory of the containers, with `shared!(T { fields })` right after it, and add the constants that set the format (`shared!(T { fields } SLOTS, GRAIN)`). It gives the structure a number, `SHAPE`, that changes with the fields, their order, types and places. A field left out does not compile. What a module keeps in the memory of the containers is also listed in its `KEPT`.
- A section is made and opened with a `Name`. `Name::shaped` puts the number in the name, so two versions with different structures each have their own section. There is no version number to raise by hand. Only when a field comes to mean something else with the same type, raise the `MEANING` beside the structure.
- Tables that coordinate every version on the machine (file locks, ports, addresses) keep one name: `Name::fixed`, with the number written down by `fixed!(T = 0x…)`. A change fails the build. The new format then needs a name of its own and a rule for living with the versions that only know the old one.

## Commits and releases

Commit messages follow [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/) (`type(scope): description`; `!` or a `BREAKING CHANGE:` footer marks a breaking change) and versions follow [SemVer](https://semver.org/). While the version starts with `0` Elfo is alpha and releases are marked as pre-releases.

A release is made by GitHub Actions (`.github/workflows/release.yml`) when a tag `v*` is pushed: it runs the format check, clippy and the tests on Windows, builds with `scripts/release.ps1` and publishes `elfo.exe`, the zip, the SHA-256 sums and notes made from the commits since the previous tag. The tag must match the version of `Cargo.toml`.

```powershell
# 1. set the version in Cargo.toml, then:
cargo update --workspace
git commit -am "chore(release): v0.2.0"
git tag v0.2.0
git push origin main v0.2.0
```

The whole suite also runs on GitHub Actions on every push to `main` (`.github/workflows/ci.yml`), on the Windows that builds the releases; it is information, and a tag does not wait for it. Run the suite on your machine before the tag: a tag whose build fails stays without a release and the fix comes in the next version.

Running the workflow by hand (Actions → release → Run workflow) does everything but publish, and `.\scripts\release.ps1` builds the same files locally in `target\dist`.

## Docs site

`docs\build.py` builds the site from `docs\content\<lang>\NN-slug.md`. It needs `python -m pip install markdown`. Each page starts with a front matter block (`title`, `section`), and the numeric prefix sets the order.
