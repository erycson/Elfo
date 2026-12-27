---
title: Isolation
section: Concepts
---

# Isolation

`elfo run <image>` can run the guest inside a Windows AppContainer and a Job Object. This page explains the layers, what the limits really do, and where the boundary is weak.

## The layers

| Layer | Purpose |
| --- | --- |
| AppContainer | A low-privilege Windows token. The guest cannot open files, pipes or network endpoints that the AppContainer is not granted. |
| Job Object | Limits memory and process count, and kills every process when the Job closes. |
| Volume permissions | Each volume folder is granted to a capability that only the containers mounting it hold. A broker in the parent process covers what the permissions cannot. |

### AppContainer

A container runs in a **less privileged AppContainer** (LPAC): it does not even get what Windows opens to every application package (files, registry keys and objects granted to `ALL APPLICATION PACKAGES`), only what its own capabilities name. It also holds `registryRead`, which Windows needs to open sockets in an LPAC.

`--isolation compat` (Compose: `isolation: compat`) runs the container in an ordinary AppContainer instead, for a case where the stricter one gets in the way. `--network none` containers always do: Windows opens no socket, not even loopback, in an LPAC without a network capability.

The profile is named `elfo.guest`. Network access depends on the container's network:

| Network | AppContainer capabilities |
| --- | --- |
| `bridge`, default, `host` | `internetClient`, `internetClientServer`, `privateNetworkClientServer` |
| `internal` | `privateNetworkClientServer` |
| `none` | none |

The sandboxed child runs from a copy of the loader executable placed in the AppContainer profile folder (`elfo-<size>-<mtime hex>.exe`), because the AppContainer must be able to read the executable. Each run also gets a per-run folder `exec-<pid>\tmp`, used as the child's `TEMP`, `TMP` and control folder.

### Job Object

The Job uses these limits: `JOB_OBJECT_LIMIT_PROCESS_MEMORY`, `JOB_OBJECT_LIMIT_ACTIVE_PROCESS`, `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, `JOB_OBJECT_LIMIT_AFFINITY` (`cpuset`) and CPU rate control (`cpus`, `cpu_shares`).

| Limit | Default | Override |
| --- | --- | --- |
| Memory | half the RAM, per process; a limit you ask for covers the whole container | `ELFO_LIMIT_MEMORY` (bytes) |
| Processes | 256 | `ELFO_LIMIT_PROCESSES` |

`run <image>` sets them from the manifest (`mem_limit`, `pids_limit`, the CPU keys and `deploy.resources.limits`), and `update` changes them while the container runs.

!!! note "The memory limit covers the whole container"
    A limit you ask for (`-m`, `mem_limit`, `update`, `ELFO_LIMIT_MEMORY`) is a cgroup over all the container's processes. The Windows kernel holds their physical memory under it with hard working set limits, so it is never exceeded; what does not fit is paged out, up to the swap of `--memory-swap` (as much as the limit unless you say otherwise, `-1` for no bound). Past memory plus swap the OOM killer kills the process with the highest badness, computed as Linux does (the memory it has touched, resident or swapped out, shared memory included, plus its page tables, adjusted by `oom_score_adj`), which exits with 137, sets `OOMKilled` and emits the `oom` event; with `--oom-kill-disable` it is suspended until `update` gives more memory. Memory a program maps and does not touch (thread stacks, the arenas of an allocator) does not count, as on Linux: the per-process Job limit on commit is never below the default of half the RAM. Nor do the files a container writes in its own root, even mapped: they stand for files on a disk, whose pages Linux drops instead of killing for them. What is in a `tmpfs` or in `/dev/shm` does count, as on Linux. Without a requested limit, only that one applies.

### Volumes and the file broker

The image and the Compose manifest reach the child through inherited memory sections (`ELFO_PACKAGE`). The guest's root file system is held in the loader's memory, and what a container changes there is saved as a writable layer in its record, so `stop` and `start` keep it (see [Containers](containers.md)). Volumes are the way to keep data after `rm` or to share it.

The guest opens the files of its volumes itself, at the speed of a native Windows program. For that, before the container starts, Elfo adds an inherited entry to the permissions of each volume folder, for an AppContainer capability derived from that folder (`rw` and `ro` have different ones), and puts in the container's token only the capabilities of the volumes it mounts. So a container cannot reach another container's volumes, and a `:ro` volume is read-only for Windows too. The entries stay on the folder; they let nothing else in, and `icacls <folder> /remove:g *<SID>` removes one. The first mount of a large folder takes longer, because Windows passes the entry on to everything in it (about 5 seconds per 100,000 files, once).

A file or folder **moved** into a volume keeps the permissions it had before. When Windows refuses the guest, the request goes to a broker in the parent process over a pipe channel (`ELFO_CHANNEL`): it checks that the path is absolute, contains no `..` and sits inside a declared volume, adds the missing entry (never through a link that leaves the volume) and answers. The next access is direct. The broker also serves whole volumes where no entry can be added: file systems without permissions (FAT, exFAT, some network shares), folders whose permissions your user may not change, and whole drives, which are left untouched. Each guest process has its own channel; after `fork` a new one is requested. In the default (less privileged) AppContainer Windows also refuses the controls that read and write links and make holes in files; the broker does those for the container, so a link in a volume costs one message to it.

## Resource limits and what enforces them

| Setting | Effect |
| --- | --- |
| `mem_limit`, `deploy.resources.limits.memory`, `-m`, `memswap_limit` | Memory cgroup of the whole container: hard physical limit, swap up to `memswap_limit` minus the limit, then the OOM killer |
| `pids_limit`, `deploy.resources.limits.pids`, `--pids-limit` | Tasks (processes and threads), as Linux's pids cgroup: `fork` and `pthread_create` get `EAGAIN` (`/sys/fs/cgroup/pids.*`). The Job also limits the active processes |
| `cpus`, `cpu_quota`/`cpu_period`, `cpu_percent`, `deploy.resources.limits.cpus` | Job CPU hard cap. Without `cpuset`, the processes also keep to a small group of performance processors (CPU Sets; `nproc` still shows the others), so that wakes do not cross the whole machine |
| `cpu_shares` | Job CPU weight |
| `cpuset`, `cpu_count` | Job CPU affinity. Logical processors 0 and 1 belong to Windows: a container never runs on them (and an affinity that names them loses them), nor counts them: `nproc`, `/proc/cpuinfo`, `/proc/stat`, `/sys/devices/system/cpu/online` and `cpuset.cpus.effective` give the processors it can run on, by their real numbers, as in Docker with a cpuset. A machine with fewer than four keeps them all |
| `ulimits`, `shm_size`, `blkio_config` rates | Enforced by the loader: open files, file size, processes, `/dev/shm` size, I/O rate |
| `mem_reservation`, `mem_swappiness` | The reservation is a hard working set minimum; swappiness sets the memory priority of the pages |
| `blkio_config` weight and per-device weight, `--blkio-weight`, `--blkio-weight-device` | Containers doing disk I/O at the same time share it in proportion to their weights (100 without one), scheduled by the loader. They see one disk, so its per-device entry replaces the weight |
| `cpuset_mems` | Anonymous memory is allocated on those NUMA nodes; a node the machine does not have is refused |
| `cpu_rt_*` | Discarded with a warning, as by Docker on a cgroup v2 host |
| `oom_kill_disable`, `oom_score_adj` | `oom_kill_disable` suspends instead of killing; `oom_score_adj` shows in `/proc` and weighs in the choice of the process to kill (-1000 is never chosen) |
| `privileged`, `cap_add`, `cap_drop`, `security_opt`, `group_add`, `sysctls` | Simulated by the loader (see [Containers](containers.md)); they never loosen the AppContainer |
| `pid`, `ipc` | `pid: host` and `container:x` share the PID namespace (`/proc`, signals). With `container:x` the orphans go to the first process of `x`, which waits for them, and its end ends the others; `ipc: shareable`, `host` and `container:x` share SysV IPC, POSIX queues and `/dev/shm` |

## ELFO_SANDBOX modes

| Value | Behavior |
| --- | --- |
| unset (or any value other than `0` and `1`) | For `run <image>`: AppContainer plus Job Object. A standalone `loader <program>` is not sandboxed. |
| `1` | Job Object only, no AppContainer. For a standalone program, the loader relaunches itself as a child inside the Job. |
| `0` | No isolation at all. For debugging. |

The child process is marked with the internal variable `ELFO_SANDBOX_CHILD=1`.

Dockerfile `RUN` steps run `elfo run` with `ELFO_SANDBOX=0`. Docker builds run as root, and the build needs to write its file system.

## Security boundary

Be realistic about what this protects.

- The AppContainer, the volume permissions and the broker restrict what the guest can reach on the host: files outside volumes, and network access by container network.
- The guest and the loader share one Windows process. The guest can run arbitrary native code, so the guest is only as contained as the AppContainer token around it. There is no virtual machine boundary. Rewriting each `syscall` makes Linux programs work, and is not a barrier: a hostile guest can find the functions of Windows in its own memory and call them.
- Windows kernel vulnerabilities, or weaknesses in AppContainer itself, are outside Elfo's control.
- Physical memory is bounded by the Windows kernel; the sum with swap is measured by the loader, so the sum can pass the limit for a moment before the OOM killer acts. It looks every 1 to 4 ms while memory use changes and as seldom as every 40 ms while nothing moves; a process also wakes it, and waits for it, at exit, at `execve`, when it releases a large range or after much data is written into its memory. When Windows itself refuses memory a program had mapped, the page is asked for again after the OOM killer made room: it ends the process that reached what a single one may commit or, with the machine out of memory, the one of highest badness. `memory.current`, `memory.peak` and `memory.swap.current` count each page the programs touched once, resident or not, also with unlimited swap (`--memory-swap -1`) and for a process ended by a signal. Of the loader they have its data in each process (2 to 7 MB in a small container), as Linux charges what the kernel keeps for a process; its code and the libraries of Windows, which are in memory once for all the containers, are not charged. Three things stay out of them, because Windows does not tell. A page of shared anonymous memory that only ever held zeros is dropped by Windows when it takes it out of memory, so it does not count until it is touched again (4 KB each; a program that fills shared memory with zeros far past the limit seems to use little more than the limit). Memory that a process touches and gives back between two looks in pieces under 1 MB may be missing from the peak, by less than 1 MB for each piece. And what other processes wrote to files in `tmpfs` or `/dev/shm` is told in steps of 4 MB, so the swap may be behind by up to 4 MB for each process that writes. A sparse file there counts 32 KB for each place written (1/64 of the `ELFO_GROWS` step), where Linux counts 4. Limits enforced inside the guest's own process (ulimits, I/O rate) are not a barrier against hostile code.
- A limit that Elfo did not set, of a Windows Job around it (a service, a build agent, a terminal with a cap) or of a machine short of memory, holds as a parent cgroup does on Linux: the tighter one applies. `free`, `/proc/meminfo` and `memory.max` show the limit of the container, not the one around it, also as on Linux. Memory that Windows refuses is still promised by a writable `mmap`, however small, and when it is touched the OOM killer makes room, as on Linux; it is `ENOMEM` for `brk` (`malloc` then asks `mmap`) and for code, and `EAGAIN` for a new thread. The stacks of threads take from that limit what they touch, and not their whole size. Elfo differs from Linux in one case: with less than an eighth of that limit left, a function whose frame has some 64 KB or more, compiled without stack probes (`-fstack-clash-protection`), may end the program with `SIGSEGV` when its thread was never that deep before, because Windows has nowhere to tell of the fault.
- Do not treat Elfo as a sandbox for hostile code in the way a VM would be. Use it for code you would otherwise run in a normal container, and keep `ELFO_SANDBOX` at its default for `run`.
- `exec` works only on running containers. `cp`, `diff`, `export` and `commit` also work on stopped ones: the writable layer is saved in the container record and `start` brings it back.
