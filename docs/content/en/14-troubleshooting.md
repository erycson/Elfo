---
title: Troubleshooting
section: Reference
---

# Troubleshooting

## Paths that start with / are rewritten (Git Bash)

Git Bash converts arguments such as `/nonexistent` into `C:/Program Files/Git/nonexistent`. Disable the conversion:

```bash
export MSYS_NO_PATHCONV=1
elfo fixtures/alpine/busybox ls /nonexistent
```

PowerShell does not do this.

## A container cannot read or write a host folder

The guest can reach host files only through declared volumes and bind mounts (see [Isolation](isolation.md)). A path outside them fails with an access error. Check that:

- The folder is listed in `volumes` (or `--volume`, `--mount`).
- The path is absolute and does not use `..`.
- A symlink inside the volume does not point outside it.

The AppContainer also needs to run the loader executable from a place it can read. Elfo copies `elfo.exe` into the AppContainer profile folder for this. If you see an access error when starting a container, try `ELFO_SANDBOX=1` (Job Object only) to find out whether the AppContainer is the cause.

## Debugging with isolation off

```powershell
$env:ELFO_SANDBOX = "0"
elfo run app.tar
```

`ELFO_SANDBOX=0` removes the AppContainer and the Job Object. Use it to separate an isolation problem from a translation problem, then turn it back on.

## Tracing

```powershell
$env:LOADER_TRACE = "1"
elfo fixtures\alpine\busybox echo hi 2> trace.log
```

The loader prints `[trace]` lines to stderr. To compare the two interception paths, set `ELFO_NO_TRAMP=1`.

## A syscall is not implemented

Elfo implements part of the Linux system call surface. If a program fails on a missing syscall or feature, see [Compatibility](compatibility.md). As on Linux, nothing is printed: the program gets an errno, usually `ENOSYS`. Set `LOADER_TRACE` to see the call.

## Orphan processes and stale records

- The Job Object kills every process of a container when the job closes, so containers should not outlive the loader that started them.
- Records in `ELFO_HOME\run\<pid>` for processes that no longer exist are cleaned up the next time Elfo lists containers, and those containers are recorded with exit code 137.
- If you need to clean up by hand, stop the container with `elfo kill <name>` or `elfo rm -f <name>`.

## `fork` or `open` fails with "Cannot allocate memory"

The processes of a container share a fixed area of memory for what they all see (names of the files in RAM, open files, sockets, processes). When it is full, `fork`, `open`, `mkdir`, `link`, `rename` and the like return `ENOMEM` and the container goes on; end processes or remove files to make room. A process that dies inside the loader prints its message and ends as if by `SIGABRT` (exit code 134), without stopping the others.

## Antivirus

Elfo rewrites machine code in memory and runs a vectored exception handler, which some security products may flag. If a product blocks or slows the loader, add an exclusion for the folder with `elfo.exe`. This is a general precaution; the repository does not document a specific product.

## Memory errors in the guest

A guest that touches memory past the end of a mapped file or outside any mapping receives `SIGBUS` or `SIGSEGV`, as on Linux; without a handler it dies with exit code 135 or 139. Run with `LOADER_TRACE` to find the access. In a container with a memory limit, a process that dies with 137 was killed by the OOM killer.

## A container with a memory limit dies with 137 while writing files

With `--memory`, what a container writes in its own filesystem is held in RAM, so the limit needs room for it: a process that writes more than fits is killed with exit code 137, and a container that still holds large files when it ends can exit with 137 too. On Linux those writes go to disk. For a program that writes large temporary files, mount a volume where it writes them, or raise the limit well above their size. A `tmpfs` mount does not help: as on Linux, what is in it counts against the limit.

## Container cannot reach another service

- Services must share a network, and none of them may use `network_mode: none`.
- Use the service name or an alias, not an IP: unless `ipv4_address` is set, a container takes a free address of the subnet, which may change.
- A service that is not listening produces "connection refused".
