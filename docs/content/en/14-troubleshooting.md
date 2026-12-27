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

## A program ends at once, or gets no input

Without `-i` the program of `run` gets no input, as with Docker: a shell or a program that reads a pipe (`... | elfo run`) needs `-i`, and a shell at a terminal `-it`.

## "another version of Elfo started it, restart it with this one"

The container was started by another version of Elfo. Stop and start it with this one. See [Containers of another version](containers.md#containers-of-another-version).

## Orphan processes and stale records

- The processes of a container end with its first one, also with `ELFO_SANDBOX=0`. In the other modes the Job Object ends them with the launcher too. The client or the window that started the container may be gone: the container goes on.
- Records in `ELFO_HOME\run\<pid>` for processes that no longer exist are cleaned up the next time Elfo lists containers, and those containers are recorded with exit code 137.
- If you need to clean up by hand, stop the container with `elfo kill <name>` or `elfo rm -f <name>`.

## `fork` or `open` fails with "Cannot allocate memory"

The processes of a container share a fixed area of memory for what they all see (names of the files in RAM, open files, sockets, processes). When it is full, `fork`, `open`, `mkdir`, `link`, `rename` and the like return `ENOMEM` and the container goes on; end processes or remove files to make room. A process that dies inside the loader prints its message and ends as if by `SIGABRT` (exit code 134), without stopping the others.

## A directory in a volume cannot be renamed, or a name is missing for a moment

NTFS refuses to rename a directory while anything in it is open (`STATUS_ACCESS_DENIED`, 0xC0000022). Elfo moves what the processes of the container have open aside, renames the directory and puts it back, so on NTFS `rename` works as on Linux. What is left:

- A file that a Windows program opened without `FILE_SHARE_DELETE` (many editors and Office do so) cannot be moved: after some 50 ms the guest gets `EBUSY`. Close the program, or its file.
- Other file systems (FAT, exFAT, some network shares) have no such steps: a directory with an open file gives `EACCES`, and `O_TMPFILE` files cannot be given a name.
- `RENAME_EXCHANGE` of two files never leaves a name without a file. With a directory, and when a directory in use is renamed, it takes several steps: the processes of the containers wait for the last one, but a Windows program can see a name missing. If the process doing it ends between two steps, what it wrote down next to the names is used to finish or undo it at the next look: a name that is missed, or the listing of its folder (two files, which both keep their names all along, are seen to at that listing). A power cut may lose that note, and then something is left under a name that starts with `.elfo~` at the top of the volume, which the guest does not see: rename it back from Windows.
- A file that a Windows program holds open without letting others delete it (no `FILE_SHARE_DELETE`) keeps its name: NTFS refuses `unlink`, renaming it, renaming another file over it and renaming a folder above it, by every call it has, and the guest gets `EBUSY`. Linux would take the name away at once. A program that shares deletion, as the files of the containers are opened, changes nothing of what Linux does.
- A second name for a link to a directory (`ln` of a symbolic link, `linkat`): when Elfo may create native Windows links (Developer Mode or an administrator), NTFS refuses a second name for them. The link is first replaced by one that only Elfo follows, with the same target, owner and times. It is not one atomic step, and from then on Windows programs do not follow that link.

## Antivirus

Elfo rewrites machine code in memory and runs a vectored exception handler, which some security products may flag. If a product blocks or slows the loader, add an exclusion for the folder with `elfo.exe`. This is a general precaution; the repository does not document a specific product.

## The first access to the files of a volume is slow

A program that goes through many files of a volume or of a bind mount takes milliseconds per file the first time and a fraction of that the second. Usually it is a real-time file scanner on the host, which looks at each file when it is first opened after it was written. The files of the image do not go through it one by one, because the container has them in memory.

To tell, read the same folder twice with a native Windows program: if its first pass is slow and its second is fast too, the time is the scanner's and not Elfo's. `LOADER_TRACE=calls` shows the same inside the container: the time is in the opens (call 257), and only in the first run.

Whether a folder is left out of the scan, or the volumes are kept on a Dev Drive, is a decision of the machine's administrator.

## Many processes at once on the files of a volume

Windows opens the files of one folder one after the other. On the machine used for these measurements, plain Windows programs open 22,000 to 24,000 files per second of the same folder, whether 8 or 16 processes do it, and with a folder for each process 73,000 with 8 and 126,000 with 16. Changing files (create, write, close) is held for the whole volume: with a folder each, 8 plain Windows processes together do 2.9 times what one does.

A container has the same limits on a named volume or a bind mount. Spread the files that processes read at the same time over several folders, one per worker for instance, and keep files that are made and thrown away in memory: the root of the container and a `tmpfs` are not held by it.

## Memory errors in the guest

A guest that touches memory past the end of a mapped file or outside any mapping receives `SIGBUS` or `SIGSEGV`, as on Linux; without a handler it dies with exit code 135 or 139. Run with `LOADER_TRACE` to find the access. In a container with a memory limit, a process that dies with 137 was killed by the OOM killer.

A program that is told there is no memory (`ENOMEM`, or `EAGAIN` for a new thread) with no limit of its own is at the limit of a Windows Job around Elfo or of the page file of the machine.

## A container with a memory limit dies with 137 while writing files

The files a container writes in its own root do not count against `--memory`, as page cache does not on Linux: they take RAM and page file of Windows, so a container can write files larger than its limit for as long as Windows has room. What does count, as on Linux, is what is in a `tmpfs` mount, in `/dev/shm` or in a memfd, along with shared anonymous memory: a process that writes more there than fits in the limit is killed with exit code 137. A program that writes large temporary files to one of those needs a higher limit, or its files in the container's root or in a volume.

## Container cannot reach another service

- Services must share a network, and none of them may use `network_mode: none`.
- Use the service name or an alias, not an IP: unless `ipv4_address` is set, a container takes a free address of the subnet, which may change.
- A service that is not listening produces "connection refused".
