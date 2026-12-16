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
- GPU device reservations (`deploy.resources.reservations.devices`, `gpus`) give the container the card (see [Graphics card](containers.md#graphics-card)); `credential_spec` is refused as by Docker for Linux containers. Bind `propagation`, `selinux` and `recursive` change nothing, as on a host without SELinux or submounts.

## Still different

- `docker build --check` and `--call` are refused through the API.
- The memory limit is enforced by the loader instead of the kernel: it checks every 1 to 50 ms, more often near the limit, so use can briefly exceed it.
- IPv6 addresses of containers (`--ip6`, `ipv6_address`) are shown but not routed.
- The build makes no attestations. Its cache travels by registry, folder or image, but not by the `gha`, `s3` and `azblob` backends, and it is not shared with BuildKit: the keys are Elfo's own.
