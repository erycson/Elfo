---
title: How it works
section: Concepts
---

# How it works

This page describes what Elfo does between `loader program` and the guest's first instruction, and how it keeps running afterward.

## Overview

```text
  Linux ELF file
       |
       v
  +-----------+   +-----------+   +----------+   +-------------+
  | mm / files|-->| ELF image |-->| rewrite  |-->| stack, VEH, |--> guest code
  | /proc     |   | (+ interp)|   | syscalls |   | entry       |    (native CPU)
  +-----------+   +-----------+   +----------+   +-------------+
                                                       |
        guest executes `syscall`  ---->  int3 / jmp stub
                                                       |
                                                       v
                                         vectored exception handler
                                                       |
                                                       v
                                      sys::* (syscall table) -> Windows
```

The guest runs in the same Windows process as the loader. Linux pointers are real pointers in that process, so reading guest memory needs no copy.

## Load sequence

`loader.rs` does these steps in order:

1. Start the memory manager (`mm`).
2. Start the file layer and `/proc`.
3. Map the ELF image, plus its interpreter when the file has `PT_INTERP`. Interpreters such as `ld-musl` are read from the guest root.
4. Rewrite the executable code.
5. Set page protections.
6. Install the vectored exception handler (VEH).
7. Build the initial stack: `argc`, `argv`, `envp` and the auxiliary vector.
8. Jump to the entry point.

`ET_EXEC` files are mapped at their fixed addresses. `ET_DYN` files (PIE and the dynamic linker) are placed in the memory arena.

## Syscall interception

x86-64 Linux programs call the kernel with the `syscall` instruction (bytes `0F 05`). Windows would not understand it. Before the guest runs, `rewrite.rs` disassembles the executable code with `iced-x86` and replaces each `syscall`:

- The default replacement is `int3` plus a `nop`. The breakpoint raises an exception, and the VEH handles the call and resumes after it.
- Faster path: when a window of at least 5 bytes ends in the `syscall`, it is replaced by a `jmp rel32` to a small stub that calls the translator directly (`sys::fast`). A window is used only if no instruction in it branches or uses RIP-relative addressing, and no jump target lands inside it. Otherwise Elfo falls back to `int3`.

As on Linux, a system call, `fork` included, leaves every register but `rax`, `rcx` and `r11` unchanged. Windows code may change some of the SIMD registers, and a cloned process starts without the others, so the stub keeps `xmm`, `ymm`, `zmm` and `mxcsr` on the stack around the call (`simd.rs`).

Setting `ELFO_NO_TRAMP` (any value) disables the jump stubs, which is useful to compare the two paths.

Only bytes proven to be instructions are changed. Executable sections also hold constants (tables, strings) that read like code, so the proof starts from what the file says is code (unwind table, symbols, entry points, Go's function table) and follows jumps, calls and `switch` tables from there. In a file without an unwind table, such as a static program after `strip`, a function that only pointers in the data lead to counts too, provided the whole section reads as instructions; the bytes the linker leaves between two sections are part of neither. A `syscall` followed by the comparison and the jump back that repeat it after a signal counts as one even where nothing leads to it. An instruction that has those two bytes inside it, in a constant, a displacement or the distance of a jump, moves to a stub that does the same without them (`rewrite/carry.rs`), since a jump into its middle would run them; it costs about 1 ns each time, and nothing for a conditional jump not taken. Any other `0F 05`, in or out of the sections said to be code, is not touched: its page is mapped without execute permission, and when the program does arrive there, the code is followed from the exact address the processor is at. If that proves the page has no `syscall` left to find, the page is opened; otherwise what runs in it runs from a copy, which is freed when the page is unmapped. Such a page is opened at the first arrival with the debug registers of every thread set to the `0F 05`s still in doubt, so it runs at full speed and stops only if one of them is about to run. There are four registers: when they are taken, a page the program keeps coming back to takes them from the one that has had them longest. An instruction that has to run alone in its own page does it with the other threads stopped. If something else in the machine takes those registers, as a debugger does, such pages are closed again and stay closed. The same happens when nothing within a jump's reach is free for a copy. Code is rewritten once and then made read-execute (W^X). A library of the image mapped with execute permission is a copy-on-write view of the image itself: only the pages with a `syscall` are patched, the rest is shared by every process that runs it and stays out of memory until executed. The patched pages are not copied by each process either: once a second process maps the same code, they are put in a section that every process of the container maps. The other executable code is a private copy. Regions that the program maps read-write-execute are handled page by page.

What the disassembly found in code mapped from an image of the local store is kept next to the image (`<image>.scans3`), so later containers of it do not disassemble the same libraries again (about 0.16 s of a PostgreSQL start, 0.3 s of a MySQL one). A container only says where in the image it had to look: the loader outside the sandbox reads those bytes from the image itself and writes the file, so a container cannot change what another one does to its code. The file is made again when the image changes, or the part of Elfo that finds the instructions, and `rmi` removes it.

!!! note "Limit"
    Two things are assumed: that a constant does not hold the exact distance to a function of the file, and that a library without an unwind table whose code reads as instructions from end to end has no constants in it. What a wrong assumption costs is a constant changed, never a `syscall` that Elfo does not see: each `0F 05` that can run is patched, moved out of its instruction, on a page without execute permission or watched by a debug register. In code the program generates (JIT) only a `syscall` it gets to is changed, because the program may read that code; the rest is watched the same way. The tests are `tests/jit.rs` and `constants_among_the_code_are_not_patched` in `tests/musl.rs`.

### Thread-local storage

Linux programs address thread-local data through the `fs` segment. With the FSGSBASE instructions (x86-64 processors since 2012, enabled by Windows 10 and later), each guest thread loads its base into the FS register itself and the accesses run untouched. Windows zeroes the register when it switches threads: the next access faults, because nothing is mapped near address 0, and the VEH puts the base back and repeats the instruction. Windows writes that fault on the stack in use, and a guest stack can be only a few KB (Go goroutines), so the accesses that have room for a jump are rewritten anyway to read the base from the thread's TEB, which cannot fault.

The base is kept in the ArbitraryUserPointer field of the TEB. Without those instructions, or with `ELFO_NO_FSGSBASE` set, every access must use it: `fs:[disp]` and `fs:[reg+disp]` are rewritten the same way. When an instruction is shorter than the 5 bytes of the jump, the simple ones after it go into the stub too. What is left (a branch in the way, stack instructions) stays as `int3` and is emulated by the VEH (`fsemu.rs`, with integer ALU operations in `alu.rs`).

## Memory model

`mm.rs` manages guest memory as an NT placeholder (the arena) sliced into 4 KB pages, in two layers:

- Regions (VMAs): what the guest asked for with `mmap`, `mprotect`, `brk` and so on.
- Views: the actual Windows mappings, created with `NtCreateSection`, `NtMapViewOfSection` and `NtUnmapViewOfSection` (`section.rs`), with NT status codes mapped to `errno`.

Private mappings are copy-on-write. A file that grows is resolved when the access faults. A file that shrinks is resolved after the syscall. NTFS will not truncate a file while any process has a view of it, so `neighbors.rs` makes other Elfo processes drop their views, lets the truncation happen and puts the views back.

Files that live in RAM use a block structure described in [Storage](storage.md#ram-files).

A container does not copy the image into RAM: a file of the image is read from the mapped image until something changes it. Large files (64 KB or more) sit on page boundaries in the unpacked `<image>.flat`, so a private `mmap` of an unchanged one is a view of that file and its pages are read on demand.

### Faults

An invalid access (past the end of a file mapping, to an unmapped range or against the page protection) becomes `SIGBUS` or `SIGSEGV`, delivered to the guest's handler, and illegal instructions and divide errors become `SIGILL` and `SIGFPE`. Without a handler the process dies, as on Linux.

## Processes

- `fork`, `vfork` and `clone` use `RtlCloneUserProcess`, the native NT process clone, which gives copy-on-write semantics. The child is a new Windows process. Processes of the same container fork at the same time.
- `execve` replaces the program inside the same Windows process (`exec.rs`).
- An image the new program also loads stays in memory: the same program, or the same dynamic
  loader. Its code is already rewritten, so only its data is renewed from the file, which makes
  500 `fork` + `exec` of a busybox applet take 0.95 s instead of 1.29 s. An image the old program
  unmapped, mapped over or made writable where the code is, is loaded again (`loader.rs`).
- Libraries mapped again are not decoded again: the patched code and its stubs are kept, in
  relative form, in the memory the container's processes share, and written over the new mapping
  (`rewrite.rs`).
- The exit code seen by the parent is the guest's `exit` value masked with `0xff`. Death by signal is reported as 128 plus the signal number.
- A table in a shared section (`tree.rs`) records parent, process group, session, stop state and pending signals for the whole process tree.
- Signals queued are held to `RLIMIT_SIGPENDING`, whose default is half of `kernel.threads-max`, itself from the memory of the machine as Linux derives it: past it `sigqueue` and `tgkill` of a real-time signal fail with `EAGAIN` and `kill` delivers without what the signal carries. POSIX timers are not counted against it.
- `sched_setaffinity`, `sched_setscheduler`, `sched_setattr`, `setpriority` and their `get` forms reach any process of the container, `setpriority` also by process group and by user, with the results and errors of Linux (`ESRCH`, `EPERM` by the credentials, `EACCES` past `RLIMIT_NICE`). `sched_rr_get_interval` gives 100 ms under `SCHED_RR`, 0 under `SCHED_FIFO` and the slice of the fair scheduler for the rest.
- `SCHED_DEADLINE` is accepted and reported as by Linux, with its refusals: `EINVAL` for runtime, deadline and period that do not fit, `EPERM` without `CAP_SYS_NICE` (or for a thread that may not run on every processor), `EBUSY` past 95 % of the processors or for an affinity that leaves one out, and `EAGAIN` for `fork` and new threads without `SCHED_FLAG_RESET_ON_FORK`. Windows has no deadline scheduler: such a thread runs at the time-critical thread priority (15), as the `SCHED_FIFO` and `SCHED_RR` ones do. No runtime is reserved or enforced, `SCHED_FLAG_DL_OVERRUN` sends no `SIGXCPU`, and the 95 % are counted in each container by itself.
- Shared state that must survive `fork` (RAM files, SysV IPC, locks) lives in memory that is inherited at the same address.
- A child tells its parent it ended as soon as it holds nothing the parent could notice (descriptors, locks, views of files on disk), without waiting for Windows to take the process down. A child with other threads still running is reported by Windows.
- The files in RAM are held for the container by one process made for that, which has no thread and never runs. The others take a handle only to the files they have open, so `fork` and the end of a process cost by what is open, not by how many files the container has (see [Storage](storage.md#ram-files)).
- When the first process of a container ends, the others are killed, as Linux does with a PID namespace. Containers that share a PID namespace are left alone.

## Threads

Each guest thread is a Windows thread. Its fs base lives in its TEB. A gate makes `fork` wait until the other threads leave the loader, so a clone never captures a thread in the middle of loader code.

Futex wait queues live in the loader's memory (`futex.rs`). Across a `fork` each process has its own queue: who wakes a futex that processes share also rings a named event, so a waiter in another process wakes at once, and it still looks at the word from time to time, which Linux allows as a spurious wake-up. `fcntl` and `flock` locks wake their waiters the same way.

## Signals

`signals.rs` and its submodules implement dispositions, masks, delivery on the guest stack, `rt_sigreturn`, and timers (`alarm`, `setitimer`, `timer_create`). Delivery builds a signal frame on the guest stack and diverts the thread to the handler. Signals sent to other processes use the process-tree table.

## Files, pipes and sockets

1:1 operations go straight to Windows. Pipes use NT pipes. Sockets use Winsock; `AF_UNIX` datagram sockets are carried over UDP loopback, and `SOCK_SEQPACKET` is a stream with a length prefix. Traffic on an `AF_UNIX` stream takes no shared lock until a descriptor is sent over it (`SCM_RIGHTS`). `poll`, `select` and `epoll` sleep on sockets through NTDLL's AFD poll (`afd.rs`) and wake as soon as there is traffic; Windows has nothing to wait on for data in a pipe, so whoever writes, reads or closes a pipe, FIFO, `eventfd` or message queue of the container rings a named event that waiters sleep on (`bell.rs`); with nobody waiting, ringing costs one memory read. What is written from outside the container, the console and files are checked periodically. Linux native AIO runs each request when it is submitted. A file opened with `O_SYNC` or `O_DSYNC` is written through to the disk. Symlinks are native relative links when possible, otherwise a WSL-style reparse point. Unix permissions are kept in a virtual table keyed by the NTFS file ID, and `cred.rs` enforces user and group checks. A new name counts as having its owner and mode from the start: a check that would refuse while another process is still creating it is made again.

Other simulated objects: FIFOs, `fcntl` and `flock` locks (in a shared named section), `inotify`, `SCM_RIGHTS`, `eventfd`, `timerfd`, `pidfd`, SysV shared memory, semaphores and queues, a `netlink` view of the network adapters, and pseudo-terminals (`/dev/ptmx`, `/dev/pts/N`) with the line discipline in the loader. The terminal of `-t` is one of them, with its state in the shared memory of the container; its other side is the console, or files for `exec -t`.

The position belongs to the open file, as on Linux: descriptors shared by `dup`, `fork` or `SCM_RIGHTS` go on from where the other was, also in a folder and in a file of `/proc`. A user other than root, and root without `CAP_DAC_OVERRIDE`, needs permission to search every folder on the way to a name (`EACCES`), in every call that names a file. Each read of a `SOCK_SEQPACKET` socket gets a whole message, also with several readers.

## /proc

`procfs.rs` serves a virtual `/proc`:

- `/proc/self` and `/proc/<pid>`: `auxv`, `cgroup`, `cmdline`, `comm`, `cwd`, `environ`, `exe`, `fd/`, `fdinfo/`, `io`, `limits`, `maps`, `mem`, `mountinfo`, `mounts`, `ns/`, `oom_score`, `personality`, `root`, `smaps`, `smaps_rollup`, `stat`, `statm`, `status`, `task/`
- `/proc/meminfo`, `/proc/cpuinfo`, `/proc/uptime`, `/proc/version`
- The name of a process and of each thread (`prctl(PR_SET_NAME)`, `pthread_setname_np`) is in `comm`, `Name` and `stat`, also for the other processes. The threads of a process write each other's `task/<tid>/comm`; `execve` gives the name of the new program
- `personality(2)` is kept for each thread and taken by its children and new programs; it is in `/proc/<pid>/personality`. With `ADDR_NO_RANDOMIZE` (as a debugger sets it) the next `execve` puts the program, its heap, its mappings and its stack at the same addresses in every run; without it Windows chooses them. `PER_LINUX32` and `UNAME26` change what `uname` says, `STICKY_TIMEOUTS` and `READ_IMPLIES_EXEC` do as on Linux, and the other flags are only kept
- In `task/<tid>`, `Pid` and field 1 of `stat` are the thread and `Tgid` is its process. `/proc/<tid>` of a thread that is not the first opens, though `/proc` does not list it
- A process started by `exec` has its parent outside the container: `PPid` and `getppid()` are 0, as with Docker
- `status` has `FDSize` (the room in the table of descriptors), `SigQ` (signals queued for the user / `RLIMIT_SIGPENDING`), `VmPin` (0: nothing pins memory), `VmLck` (what `mlock`, `mlock2`, `MAP_LOCKED` and `mlockall` hold, within `RLIMIT_MEMLOCK` and with the errors of Linux; nothing is kept in RAM because of them) and `VmPTE` (the page tables Linux would use for the pages that are mapped). `Cpus_allowed` has a digit for each four processors of the machine, with a comma every 32 processors. `/proc/thread-self` leads to the folder of the calling thread
- `/proc/<pid>/root/...` and `/proc/<pid>/cwd/...` lead to the files under those folders, also in the middle of a path and for the other processes of the container
- `mounts`, `limits`, `oom_score` and `oom_score_adj` of a process, `/proc/sys`, and also `/sys/class/net` and `/sys/fs/cgroup`
- A process is asked for its own `maps`, `smaps`, `fd`, `fdinfo`, `io`, `stat`, `statm`, `status`, `auxv` and `ns`, also while a signal has it stopped or its container is paused. `smaps` and `smaps_rollup` are measured page by page, and `VmRSS` is their sum, without the memory of the loader. A page Windows took from the working set is resident but not `Referenced`, and is in `Swap` once it is only in the page file

Some `stat` fields are reported as zero.

## Guest environment

The guest does not see the Windows environment.

A process of a container gets what Docker gives it: `PATH` (the default below) and `HOSTNAME`, over them the variables of the image and of the user (`-e`, `--env-file`, `environment`), `TERM=xterm` only with a terminal (`-t`), and `HOME`, when it is not set, from the `/etc/passwd` entry of the user the process runs as (`/` without one). `exec` takes the variables of the container, with the `HOME` of its own user and the `TERM` of its own terminal; a health check has no terminal. A `RUN` of a build has no `HOSTNAME`.

For a program run directly (`elfo ./prog`), the loader removes every `ELFO_*` variable, `LOADER_TRACE`, `PROCESSOR_*`, a list of Windows-only variables and any value that is a Windows path. It then fills defaults when missing:

| Variable | Default |
| --- | --- |
| `PATH` | `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin` |
| `HOME` | `/root` |
| `USER` | `root` |
| `LOGNAME` | `root` |
| `SHELL` | `/bin/sh` |
| `TERM` | `xterm-256color` |

## Tracing

Set `LOADER_TRACE` to print `[trace]` lines to stderr from the loader's internals. At its end each process says how many times it arrived at a page mapped without execute permission: many arrivals at the same page make a program slow. `LOADER_TRACE=calls` prints no trace: at its end each process says, in `[calls]` lines, how many times it made each system call and how long they took, and the requests it made to the loader outside the sandbox.
