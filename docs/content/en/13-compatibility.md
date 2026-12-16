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
- Memory, CPU, pids, ulimits, shared memory and I/O rate limits are applied, and `update` changes them while the container runs. The memory limit is a cgroup of the whole container, held by the Windows kernel, with swap (`--memory-swap`), an OOM killer and `--oom-kill-disable`. `mem_reservation` and `mem_swappiness` act as working set minimum and memory priority, and block I/O weights are proportions between containers (see [Isolation](isolation.md)).
- Capabilities, groups, sysctls, `init`, fixed IP and MAC addresses, namespace modes, devices and `--sig-proxy`: see [Containers](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` and the `config --no-*` flags work as described in [Containers](containers.md).
- GPU device reservations (`deploy.resources.reservations.devices`, `gpus`) give the container the card (see [Graphics card](containers.md#graphics-card)); `credential_spec` is refused as by Docker for Linux containers. Bind `propagation`, `selinux` and `recursive` change nothing, as on a host without SELinux or submounts.

## Still different

- Memory plus swap counts the pages with content and the data of every `read`. A page a program fills with zeros by its own instructions (`memset` on new memory) is given back by Windows if it pages it out before the loader looks, and is then not counted.
- The build cache is BuildKit's (registry, local, inline, S3, Azure Blob, GitHub Actions), but a step is run again, and left out of an export, when its key cannot be derived exactly: `COPY` with `--exclude` or `--parents`, git and HTTP sources, and the diff and nested-build operations. The steps on a base image that only Elfo has (built and not pushed) are cached for Elfo alone.
- A `COPY` from the build context matches when the files have the same modes. Elfo, like a client on Linux, sends `0644`, or `0755` for programs; a `docker` client on Windows sends `0755` for every file, so its cache is not used for those steps and those after them.
- `macvlan` and `ipvlan` networks do not reach the physical network: a separate MAC or a new address on the card needs a driver or administrator rights.
- SCTP has no multihoming, so a peer shows one address, and Windows programs cannot reach an SCTP port.
- NFS volumes with `sec=krb5` are refused.
- A file of a container's private in-memory file system (`tmpfs`, `/dev/shm`) cannot be passed to another container over `SCM_RIGHTS`.
- [CDI hooks](08-containers.md#cdi-hooks): a Linux hook runs inside the container instead of on the host, a Windows one works on a copy of the rootfs, and `poststop` sees no rootfs.
- CUDA programs built on `libcudart`, PyTorch included, need a glibc image and a host with WSL.
- Vulkan and OpenGL do not reach the card in a program executed after `fork` when the parent had already used it (OpenGL runs on the CPU): the Windows driver does not survive the copy. The same holds for CUDA in images without glibc or on hosts without WSL.
