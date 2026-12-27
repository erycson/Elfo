---
title: Docker compatibility
section: Reference
---

# Docker compatibility

Elfo follows Docker's behavior. This page lists what is closed and what still differs because Windows has no equivalent.

## Behaves like Docker

- Foreground `run` is a client of the container and writes its log. `attach`, `start -ai` and the detach keys (`ctrl-p,ctrl-q`) work, and the container goes on when its client is gone.
- `--network container:x` and `--pid container:x`, and exit status 125, 126 and 127 of a `run` that fails.
- Permissions of files are checked for users other than root, and for root without `CAP_DAC_OVERRIDE`.
- `pull` prints Docker's output and keeps the registry digest (`RepoDigests`).
- Anonymous volumes are real volumes: listed by `volume ls`, kept by `rm`, removed by `rm -v` or `--rm`.
- CPU limits (`--cpus`, `--cpu-period/--cpu-quota`, `--cpu-shares`, `--cpuset-cpus`, and Compose `cpus`, `cpu_percent`, `cpu_shares`, `cpuset`) are applied through the Job Object.
- `run` (with options) and `create` pull a missing image, `logs --since/--until` filter by the time of writing, and `update` also works on containers created by Compose.
- Pseudo-terminals (`/dev/ptmx`), `pid` and `ipc` sharing between containers, and a writable layer that survives `stop`.

## Also like Docker

- The build cache is BuildKit's (registry, local, inline, S3, Azure Blob, GitHub Actions). A base image that exists only on this machine has no registry digest, so, as with Docker, the steps on it are reused only where that same image is.
- `-P` publishes the image's exposed ports, and UDP ports and `host_ip` are honored.
- Memory, CPU, pids, ulimits, shared memory and I/O rate limits are applied, and `update` changes them while the container runs. The memory limit is a cgroup of the whole container, held by the Windows kernel, with swap (`--memory-swap`), an OOM killer and `--oom-kill-disable`. `mem_reservation` and `mem_swappiness` act as working set minimum and memory priority, and block I/O weights are proportions between containers (see [Isolation](isolation.md)).
- Capabilities, groups, sysctls, `init`, fixed IP and MAC addresses, namespace modes, devices and `--sig-proxy`: see [Containers](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` and the `config --no-*` flags work as described in [Containers](containers.md).
- GPU device reservations (`deploy.resources.reservations.devices`, `gpus`) give the container the card (see [Graphics card](containers.md#graphics-card)); `credential_spec` is refused as by Docker for Linux containers. Bind `propagation`, `selinux` and `recursive` change nothing, as on a host without SELinux or submounts.

## Still different

- `macvlan` and `ipvlan` networks do not reach the physical network: a separate MAC or a new address on the card needs a driver or administrator rights. Docker Desktop for Windows does not support `macvlan` either.
- Windows programs cannot reach an SCTP port: Windows has no SCTP.
- NFS with Kerberos: the credentials are the files in `ELFO_HOME` (`krb5.keytab` and `krb5cc_<uid>`); there is no `rpc.gssd`, so no kernel keyring or directory collection of the host is searched, and of the PKINIT identities, smart cards (`PKCS11:`) are not read, as the container has no reader. FAST armour is not asked for, as `rpc.gssd` does not either; a ticket that `kinit -T` obtained is used from the cache.
- A file of an NFS volume or a sound device passed to another container over `SCM_RIGHTS` is served by the container that sent it: once that one ends, operations on it fail with `EIO`. A received mixer or MIDI descriptor needs the sound device in the receiving container.
- [CDI hooks](08-containers.md#cdi-hooks): a Linux hook runs inside the container instead of on the host, a Windows one works on a copy of the rootfs, and `poststop` sees a copy too.
- CUDA programs built on `libcudart`, PyTorch included, need a glibc image and a host with WSL.
- Vulkan and OpenGL do not reach the card in a program executed after `fork` when the parent had already used it (OpenGL runs on the CPU): the Windows driver does not survive the copy. The same holds for CUDA in images without glibc or on hosts without WSL.
- `ptrace` attaches, stops and lets go of threads (`PTRACE_TRACEME`, `ATTACH`, `SEIZE`, `INTERRUPT`, `LISTEN`, `CONT`, `DETACH`, `KILL`) and tells the tracer of their signals; the registers (also the extended ones) and the memory of a stopped thread can be read and written, with the code as the program has it. It stops at both ends of each system call and lets the tracer change them (`SYSCALL`, `SYSEMU`, `GET_SYSCALL_INFO`). Single steps, breakpoints and the debug registers (hardware breakpoints and watchpoints) work too. So do the events of `SETOPTIONS`, with the new threads and children traced from birth (`strace -f`). There are no `PTRACE_O_TRACESECCOMP`, `PTRACE_SINGLEBLOCK` nor stops of the other threads at `exit_group`, and what `vfork` makes does not hold its parent. `process_vm_readv` and `/proc/<pid>` work, with the same permissions as on Linux.
