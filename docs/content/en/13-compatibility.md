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
- `run` (with options) and `create` pull a missing image, `logs --since/--until` filter by the time of writing, and `update` also works on containers created by Compose.
- Pseudo-terminals (`/dev/ptmx`), `pid` and `ipc` sharing between containers, and a writable layer that survives `stop`.

## Also like Docker

- `-P` publishes the image's exposed ports, and UDP ports and `host_ip` are honored.
- Memory, CPU, pids, ulimits, shared memory and I/O rate limits are applied, and `update` changes them while the container runs. The memory limit covers the whole container, with an OOM killer, and `--memory-swap` sets the RAM plus swap total. `mem_swappiness`, `mem_reservation` and block I/O weights are validated and reported, not enforced (see [Isolation](isolation.md)).
- Capabilities, groups, sysctls, `init`, fixed IP and MAC addresses, namespace modes, devices and `--sig-proxy`: see [Containers](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` and the `config --no-*` flags work as described in [Containers](containers.md).

## Still different

- `use_api_socket` has no effect: there is no Docker API socket.
- `--parallel` only limits image pulls: services start one after another.
- The memory limit is checked every 10 to 50 ms instead of by the kernel, so use can briefly exceed it.
- `volumes.bind.propagation`/`selinux`/`recursive` are accepted and change nothing.
- `uid`/`gid`/`mode` of secrets and configs and network `driver_opts` are not applied, and `network connect --ip` and similar options have no effect.
- `deploy.restart_policy.delay`/`window` and device reservations are not applied.
- The build has no cache and ignores the BuildKit, network and resource flags.
- `credential_spec` is rejected.
