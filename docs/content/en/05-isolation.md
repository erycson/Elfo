---
title: Isolation
section: Concepts
---

# Isolation

`loader run <image>` can run the guest inside a Windows AppContainer and a Job Object. This page explains the layers, what the limits really do, and where the boundary is weak.

## The layers

| Layer | Purpose |
| --- | --- |
| AppContainer | A low-privilege Windows token. The guest cannot open files, pipes or network endpoints that the AppContainer is not granted. |
| Job Object | Limits memory and process count, and kills every process when the Job closes. |
| File broker | The parent process opens host paths on the guest's behalf, but only inside declared volume roots. |

### AppContainer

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
    A limit you ask for (`-m`, `mem_limit`, `update`, `ELFO_LIMIT_MEMORY`) bounds the physical memory of all the container's processes: the parent watches it and kills the largest process with `SIGKILL`, like the Linux OOM killer (`--oom-kill-disable` turns this off). The Job's own commit limit is per process and set 1 GiB above it. Without a requested limit, only the per-process Job limit applies.

### File broker

The image and the Compose manifest reach the child through inherited memory sections (`ELFO_PACKAGE`). The guest's root file system is held in the loader's memory, and what a container changes there is saved as a writable layer in its record, so `stop` and `start` keep it (see [Containers](containers.md)). Volumes are the way to keep data after `rm` or to share it.

For volumes, the child sends requests over a pipe channel (`ELFO_CHANNEL`). The parent checks that the path is absolute, contains no `..` and sits inside a declared root, then opens it and returns the handle with `DuplicateHandle`. For links it also checks that the target stays inside a root. No ACL on the host is changed. Broker roots are the volumes' host folders, anonymous ones included (under `ELFO_HOME\volumes`), and the parent folders of cache logs. Each guest process has its own channel; after `fork` a new one is requested.

## Resource limits and what enforces them

| Setting | Effect |
| --- | --- |
| `mem_limit`, `deploy.resources.limits.memory`, `-m` | Limit for the whole container: above it, the largest process is killed with `SIGKILL`. `memswap_limit` replaces it with the RAM plus swap total; `-1` removes it |
| `pids_limit`, `deploy.resources.limits.pids`, `--pids-limit` | Job limit on active processes |
| `cpus`, `cpu_quota`/`cpu_period`, `cpu_percent`, `deploy.resources.limits.cpus` | Job CPU hard cap |
| `cpu_shares` | Job CPU weight |
| `cpuset`, `cpu_count` | Job CPU affinity |
| `ulimits`, `shm_size`, `blkio_config` rates | Enforced by the loader: open files, file size, processes, `/dev/shm` size, I/O rate |
| `blkio_config` weights, `mem_swappiness`, `mem_reservation`, `cpu_rt_*`, `cpuset_mems` | Validated like Docker and visible to the guest; Windows enforces nothing |
| `oom_kill_disable`, `oom_score_adj` | `oom_kill_disable` turns the OOM killer off; `oom_score_adj` shows in `/proc` but does not change which process is killed |
| `privileged`, `cap_add`, `cap_drop`, `security_opt`, `group_add`, `sysctls` | Simulated by the loader (see [Containers](containers.md)); they never loosen the AppContainer |
| `pid`, `ipc` | `pid: host` and `container:x` share the PID namespace (`/proc`, signals); `ipc: shareable`, `host` and `container:x` share SysV IPC, POSIX queues and `/dev/shm` |

## ELFO_SANDBOX modes

| Value | Behavior |
| --- | --- |
| unset (or any value other than `0` and `1`) | For `run <image>`: AppContainer plus Job Object. A standalone `loader <program>` is not sandboxed. |
| `1` | Job Object only, no AppContainer. For a standalone program, the loader relaunches itself as a child inside the Job. |
| `0` | No isolation at all. For debugging. |

The child process is marked with the internal variable `ELFO_SANDBOX_CHILD=1`.

Dockerfile `RUN` steps run `loader run` with `ELFO_SANDBOX=0`. Docker builds run as root, and the build needs to write its file system.

## Security boundary

Be realistic about what this protects.

- The AppContainer and the broker restrict what the guest can reach on the host: files outside volumes, and network access by container network.
- The guest and the loader share one Windows process. The guest can run arbitrary native code, so the guest is only as contained as the AppContainer token around it. There is no virtual machine boundary.
- Windows kernel vulnerabilities, or weaknesses in AppContainer itself, are outside Elfo's control.
- The memory limit is enforced by the loader, which checks physical memory every 10 to 50 ms, not by the kernel. Limits enforced inside the guest's own process (ulimits, I/O rate) are not a barrier against hostile code.
- Do not treat Elfo as a sandbox for hostile code in the way a VM would be. Use it for code you would otherwise run in a normal container, and keep `ELFO_SANDBOX` at its default for `run`.
- `exec` works only on running containers. `cp`, `diff`, `export` and `commit` also work on stopped ones: the writable layer is saved in the container record and `start` brings it back.
