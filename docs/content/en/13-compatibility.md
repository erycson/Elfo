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

- `-P` publishes the image's exposed ports, and UDP ports and `host_ip` are honored.
- Memory, CPU, pids, ulimits, shared memory and I/O rate limits are applied, and `update` changes them while the container runs. Swap, OOM and block I/O weights are validated and reported, not enforced (see [Isolation](isolation.md)).
- Capabilities, groups, sysctls, `init`, fixed IP and MAC addresses, namespace modes, devices and `--sig-proxy`: see [Containers](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` and the `config --no-*` flags work as described in [Containers](containers.md).

## Still different

- `pid: host` (or `container:x`) and IPC sharing with the host or another container have no effect.
- `use_api_socket` has no effect: there is no Docker API socket.
- `--parallel` never starts services at the same time; the result is the same, only slower to start.
- The memory limit is per process, not for the whole container.
- There is a single terminal (`pts/0`): programs cannot create pseudo-terminals through `/dev/ptmx`.
- Mount options (`volumes.bind.*`, tmpfs `size`/`mode`), network options (`--subnet`, `ipam`), and `uid`/`gid`/`mode` of secrets and configs are not applied.
- `deploy.restart_policy.delay`/`window` and device reservations are not applied.
- The build has no cache and ignores the BuildKit, network and resource flags.
- `run` ignores `--pull`, `--log-driver`, `--log-opt`, `--cidfile`, `--detach-keys` and `--health-start-interval`.
- `logs --since/--until` do not filter, and `logs -t` shows the time of printing.
- `update` does not change containers created by Compose, and `credential_spec` is rejected.
