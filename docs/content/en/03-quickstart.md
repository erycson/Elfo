---
title: Quickstart
section: Getting started
---

# Quickstart

This page assumes you built `elfo.exe` and downloaded the static BusyBox fixture (see [Install](install.md)). The commands are PowerShell.

## 1. Run a static binary

`loader <program> [args...]` loads an ELF file and runs it. A subcommand name such as `run` or `build` is recognized only when the first argument is not an existing file.

```powershell
elfo fixtures\alpine\busybox echo hi world
```

In this standalone mode the guest's root is the program's folder (or `ELFO_ROOT`), and files the program writes go to the real disk. Setting `ELFO_TMPFS=/tmp` keeps `/tmp` in RAM instead. See [Storage](storage.md).

## 2. Build an image from a root file system

An image can be built from a folder (the rootfs) plus a small Compose file that names the entrypoint.

```powershell
# rootfs\bin\busybox is the static busybox
@'
services:
  app:
    entrypoint: /bin/busybox
'@ | Set-Content build.yml

elfo build rootfs build.yml -o app.tar
```

The command prints a line such as `[loader] image app.tar: <n> entries`. Run it:

```powershell
@'
services:
  app:
    image: app.tar
'@ | Set-Content run.yml

elfo run app.tar -f run.yml sh -c "echo hello; exit 3"
```

The exit code of the guest becomes the exit code of `elfo` (here, 3).

## 3. Build from a Dockerfile

A Dockerfile can start `FROM scratch`:

```dockerfile
FROM scratch
COPY busybox /bin/busybox
ENTRYPOINT ["/bin/busybox"]
```

Build it, giving it a name in the local store, and run it like a Docker container:

```powershell
elfo build -t bb .\context
elfo run --name a -e X=42 bb sh -c 'echo v=$X; exit 3'
elfo ps -a
elfo logs a
elfo inspect -f "{{.State.ExitCode}}" a
elfo wait a
elfo rm a
```

`run` and `create` pull an image that is missing, as Docker does (`--pull missing` by default; also `always` and `never`). The forms with `-f compose.yml` also download a missing image, and follow the `pull_policy` of the file.

## 4. Bring up a Compose project

```powershell
elfo compose -f compose.yml -p proj up -d
elfo compose -f compose.yml -p proj ps
elfo compose -f compose.yml -p proj logs
elfo compose -f compose.yml -p proj down
```

With a service named `db`, `ps` lists a container named `proj-db-1` with the status `Up`. Services on the same project network reach each other by name. See [Compose](compose.md) and [Networking](networking.md).

## Next steps

- [How it works](how-it-works.md) explains what happens when the binary runs.
- [Isolation](isolation.md) explains what a container can touch.
- [Configuration](configuration.md) lists every environment variable.
