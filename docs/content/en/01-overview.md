---
title: Overview
section: Getting started
---

# Overview

Elfo is a loader written in Rust that runs unmodified Linux x86-64 ELF binaries directly on Windows. There is no virtual machine, no Linux kernel and no WSL. The binary is mapped into the loader's own process, its `syscall` instructions are intercepted, and each call is translated into a Windows operation.

On top of the loader, Elfo runs programs as light containers and mimics the Docker CLI and Docker Compose. You can build an image from a Dockerfile, run it, publish ports, mount volumes and bring up a Compose project, all on a plain Windows host.

## What Elfo is

- A syscall translator. Guest code runs natively on the CPU; only the system calls are emulated.
- A simulator of what Windows lacks: `mmap`, `/proc`, `fork`, signals, Unix permissions, pseudo-terminals, SysV IPC, FIFOs, inotify and more.
- A container runtime for a single Windows machine. Isolation uses an AppContainer and a Job Object (see [Isolation](isolation.md)).
- A command-line tool shaped like Docker: `elfo run`, `elfo build`, `elfo ps`, `elfo compose up` and the rest.

## What Elfo is not

- It is not a Linux kernel. There are no kernel namespaces, no cgroups and no real devices: Elfo simulates what a program sees of them (capabilities, `/sys/fs/cgroup`, `/dev`). The few options with no equivalent are listed in [Compatibility](compatibility.md).
- It is not a hypervisor. It runs only x86-64 Linux binaries, on an x86-64 Windows host.
- It does not convert programs. The guest is the original ELF file.
- It is not a daemon. The commands are the loader's own subcommands; `elfo api` serves the Docker Engine API when a client needs it (see [Containers](containers.md#docker-api)).

See [Compatibility](compatibility.md) for the detailed feature checklist.

## When to use it

Elfo fits when you want to run Linux user-space programs or container images on Windows with little overhead and without installing a VM or a Linux subsystem. It is also useful as a test bed: the guest's files can live in RAM, and the guest sees a fully simulated environment.

It is a poor fit for programs that need real kernel features: raw devices, kernel namespaces, cgroup accounting, kernel modules, or privileged networking.

## Main features

| Area | What Elfo provides |
| --- | --- |
| Execution | Static and dynamic x86-64 ELF (musl and glibc), PIE, `PT_INTERP` interpreters, `execve`, threads, `fork`/`vfork`/`clone` |
| Memory | Simulated `mmap` (private copy-on-write, shared with write-back), RAM-backed files |
| Files | Real disk by default, optional in-RAM file system, virtual `/proc`, `/dev`, `/etc/hosts`, Unix permissions |
| Processes | Process tree, signals, timers, SysV IPC, futexes, pipes, FIFOs, pseudo-terminals, `inotify`, `eventfd`, `timerfd` |
| Network | Winsock sockets, guest-visible ports, addresses from the subnets (IPv4 and IPv6), embedded DNS, closed networks |
| Containers | Registry, logs, events, restart policies, health checks, `exec`, `cp`, `diff`, `commit` |
| Images | Dockerfile build, rootfs build, OCI and `docker save` images, pull and push |
| Compose | Projects, networks, volumes, profiles, `depends_on`, `develop.watch` |
| Isolation | AppContainer, Job Object limits, volume access through Windows permissions |

## Comparison with WSL2 and Docker Desktop

| | Elfo | WSL2 | Docker Desktop |
| --- | --- | --- | --- |
| Linux kernel | None (syscalls translated) | Real kernel in a lightweight VM | Real kernel in a VM |
| Memory overhead | The loader process only | A VM with its own memory | A VM with its own memory |
| Kernel features (namespaces, cgroups, devices) | No | Yes | Yes |
| Resource limits | CPU and process count through a Job Object; memory, for the whole container, through the loader's OOM killer; ulimits, `/dev/shm` size and I/O rate in the loader | cgroups | cgroups |
| Isolation | AppContainer and Job Object | VM boundary | VM boundary |
| Syscall coverage | Partial: what Elfo implements | Complete | Complete |
| Docker Engine API | With `elfo api`, no daemon needed | Not by itself | Yes |

The honest trade-off: Elfo starts fast and needs no VM, but it implements only part of the Linux system call surface, and its isolation is weaker than a virtual machine boundary. A program that uses a syscall Elfo does not implement will fail.

!!! note "Status"
    The project roadmap is closed: every planned step was finished. The history is in the git repository. Coverage of Docker features is tracked in [Compatibility](compatibility.md).

## Next steps

- [Install](install.md) Elfo.
- Follow the [Quickstart](quickstart.md).
- Read [How it works](how-it-works.md) to understand the design.
