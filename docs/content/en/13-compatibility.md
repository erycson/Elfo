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
- Memory, CPU, pids, ulimits, shared memory and I/O rate limits are applied, and `update` changes them while the container runs. The memory limit is a cgroup of the whole container, held by the Windows kernel, with swap (`--memory-swap`), an OOM killer and `--oom-kill-disable`. `mem_reservation`, `mem_swappiness` and the block I/O weight act as working set minimum, memory priority and I/O priority class (see [Isolation](isolation.md)).
- Capabilities, groups, sysctls, `init`, fixed IP and MAC addresses, namespace modes, devices and `--sig-proxy`: see [Containers](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` and the `config --no-*` flags work as described in [Containers](containers.md).
- GPU device reservations (`deploy.resources.reservations.devices`, `gpus`) give the container the card (see [Graphics card](containers.md#graphics-card)); `credential_spec` is refused as by Docker for Linux containers. Bind `propagation`, `selinux` and `recursive` change nothing, as on a host without SELinux or submounts.

## Still different

- The Docker API (`elfo api`) has no BuildKit service: `docker build` needs `DOCKER_BUILDKIT=0`. `docker rename` of a running container is refused.
- Memory plus swap counts the pages with content and the data of every `read`. A page a program fills with zeros by its own instructions (`memset` on new memory) is given back by Windows if it pages it out before the loader looks, and is then not counted.
- Block I/O weights are priority classes, not proportions.
- A `type: tmpfs` volume is not shared between containers running at the same time, and `type: nfs` volumes are not supported: Windows only has an NFS client as an optional feature that needs an administrator.
- IPv6 addresses of containers (`--ip6`, `ipv6_address`) are shown but not routed.
- The build forwards no SSH agent, makes no attestations and keeps its cache only in folders, not in a registry.
