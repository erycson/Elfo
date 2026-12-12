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

## Still different (and why)

- `cp`, `exec`, `diff`, `commit`, `top`, `attach` need a running container: a stopped container has no writable layer on disk.
- `exec -i` reads all stdin before starting the command; `exec -t` is ignored (no terminal device).
- Networks share one table of published ports; UDP and `host_ip` are not told apart.
- `volume update` has no meaning (`[n/a]`).
- Memory limits are per process. Other cgroup keys (blkio, devices, namespaces, fixed IPs) have no Windows equivalent and are accepted with a warning.
- `--parallel`, `--ansi`, `--compatibility`, `--all-resources` are accepted; output is always plain.
- `config --no-interpolate`, `--no-normalize`, `--no-path-resolution`, `--no-consistency`, `--resolve-image-digests` are accepted with a warning: the model is always resolved.
