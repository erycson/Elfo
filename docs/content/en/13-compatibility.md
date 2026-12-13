---
title: Docker compatibility
section: Reference
---

# Docker compatibility

Elfo follows Docker's behavior. This page lists what is closed and what still differs because Windows has no equivalent.

## Behaves like Docker

- Foreground `run` writes the container log.
- `pull` prints Docker's output and keeps the registry digest (`RepoDigests`).
- Anonymous volumes are real volumes: listed by `volume ls`, kept by `rm`, removed by `rm -v` or `--rm`.
- CPU limits (`--cpus`, `--cpu-period/--cpu-quota`, `--cpu-shares`, `--cpuset-cpus`, and Compose `cpus`, `cpu_percent`, `cpu_shares`, `cpuset`) are applied through the Job Object.

## Also like Docker

- Memory, CPU, pids, ulimits, shared memory, swap, OOM and block I/O limits are applied, and `update` changes them while the container runs.
- Capabilities, groups, sysctls, `init`, fixed IP and MAC addresses, namespace modes, devices and `--sig-proxy`: see [Containers](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` and the `config --no-*` flags work as described in [Containers](containers.md).

## Still different (and why)

- `volume update` has no meaning (`[n/a]`).
- `-P` does not publish image ports automatically.
- `pid: host` and IPC sharing with the host or another container have no effect: Windows processes are not Linux processes.
- `use_api_socket` has no effect: there is no Docker API socket.
- `--parallel` never starts services at the same time; the result is the same as Docker's, only slower to start.
