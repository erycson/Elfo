# Elfo: project instructions

Rust loader that runs Linux x86-64 binaries on Windows, translating syscalls (int3 + VEH).
Always answer the user in Portuguese.

## Working rules

- **Simulate internally what Windows lacks:** mmap, /proc, fork, signals, etc. RAM controls the simulation, but the data lives in files with the same behavior. A write to a guest file writes to the real disk. A writable `MAP_SHARED` writes back to the file (munmap, msync, exit).
- **No loose ends:** when a step or task finishes, test it, run clippy (`-D warnings`) and commit. Do not leave code uncommitted or untested.
- **Commits and versions:** commit messages follow Conventional Commits 1.0.0 and versions follow SemVer. A release: set the version in Cargo.toml, commit (`chore(release): vX.Y.Z`), tag `vX.Y.Z` and push; `.github/workflows/release.yml` builds and publishes it.
- **Roadmap closed:** the steps and the project/measurement notes live in the git history (`git show ea5afb4:DEGRAUS.md`); the file was removed because nothing was left open.

## Performance: go straight to the lowest level

- **Start with NTDLL** (`Nt*` calls, declared by hand from `ntdll.dll`) whenever it gives more performance than the Win32 layer. This applies to every step, not just the current one. Process creation (fork, clone) is the main case: start with `NtCreateUserProcess` or equivalent, not `CreateProcess`.
- **Guest memory is application memory.** An in-RAM file (`ELFO_TMPFS`) and `mmap` over it live in the loader's memory and disappear when the process ends. None of it goes to a host file.
- **Shared access control stays inside the memory** the loader manages. Windows offers no such general control between processes, so the loader does it.
- **1:1 I/O goes straight to Windows.** Only what Windows lacks natively is simulated (mmap, /proc, fork, signals).

## Tools

- **Test fixture compiler:** Zig, via `python -m ziglang cc` (target `x86_64-linux-musl`). Script in `fixtures/build.ps1`. Requires `python -m pip install ziglang`. There is no gcc or clang on the PATH.
- **Alpine binaries** (busybox, musl, dynamic busybox): downloaded by `fixtures/alpine/fetch.ps1` and `fixtures/alpine-dyn/fetch.ps1`. They are kept out of git.
- **Git Bash:** set `MSYS_NO_PATHCONV=1` when passing `/...` paths to the loader; otherwise Git Bash rewrites `/nonexistent` to `C:/Program Files/Git/...`.
- **File edits:** the project uses CRLF in some files. When editing with Python, preserve each file's line endings.

## Tests

- `cargo test` runs unit and integration tests. The busybox tests are skipped if the binary does not exist.
- `cargo clippy --all-targets -- -D warnings` must pass before committing.
