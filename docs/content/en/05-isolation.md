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

The Job uses these limits: `JOB_OBJECT_LIMIT_PROCESS_MEMORY`, `JOB_OBJECT_LIMIT_ACTIVE_PROCESS` and `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.

| Limit | Default | Override |
| --- | --- | --- |
| Memory | 2 GiB | `ELFO_LIMIT_MEMORY` (bytes) |
| Processes | 256 | `ELFO_LIMIT_PROCESSES` |

`run <image>` sets both from the manifest: `mem_limit`, `pids_limit`, and `deploy.resources.limits`.

!!! note "The memory limit is per process"
    `JOB_OBJECT_LIMIT_PROCESS_MEMORY` caps each process, not the whole Job. A container with many processes can use more than the limit in total. Elfo has no job-wide memory cap.

### File broker

The image and the Compose manifest reach the child through inherited memory sections (`ELFO_PACKAGE`). The guest's root file system is held in the loader's memory, so writes to it vanish when the container ends. Persistence needs a volume.

For volumes, the child sends requests over a pipe channel (`ELFO_CHANNEL`). The parent checks that the path is absolute, contains no `..` and sits inside a declared root, then opens it and returns the handle with `DuplicateHandle`. For links it also checks that the target stays inside a root. No ACL on the host is changed. Broker roots are the volumes' host folders, the anonymous volumes in `containers\<name>\anon`, and the parent folders of cache logs. Each guest process has its own channel; after `fork` a new one is requested.

## Resource limits: real and accepted

| Setting | Effect |
| --- | --- |
| `mem_limit`, `deploy.resources.limits.memory`, `-m` | Real (per-process Job limit) |
| `pids_limit`, `deploy.resources.limits.pids`, `--pids-limit` | Real (active process limit) |
| `cpus`, `cpu_shares`, `cpu_quota`, `cpuset`, `blkio_config`, `memswap_limit`, `ulimits`, `shm_size` and similar | Accepted with a warning, no effect |
| `privileged`, `cap_add`, `cap_drop`, `security_opt`, `sysctls` | Accepted with a warning, no effect: the AppContainer is the boundary |
| `ipc`, `pid`, `uts`, `devices`, `gpus`, `runtime` and similar | Accepted with a warning, no effect: there are no namespaces or devices |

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
- The memory limit is per process. The CPU, disk I/O and swap limits are not enforced.
- Do not treat Elfo as a sandbox for hostile code in the way a VM would be. Use it for code you would otherwise run in a normal container, and keep `ELFO_SANDBOX` at its default for `run`.
- `exec` works only on running containers. `cp`, `diff`, `export` and `commit` also work on stopped ones: the writable layer is saved in the container record and `start` brings it back.
