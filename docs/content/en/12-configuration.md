---
title: Configuration
section: Reference
---

# Configuration

## Environment variables

### Variables you can set

| Variable | Meaning | Default |
| --- | --- | --- |
| `ELFO_HOME` | Folder for images, volumes, containers, events and credentials | `%USERPROFILE%\.elfo` |
| `ELFO_ROOT` | Guest root in standalone mode | The program's folder |
| `ELFO_TMPFS` | Comma-separated guest path prefixes kept in RAM. `/` means everything. | Unset: all on disk |
| `ELFO_GROWS` | RAM file segment size: `kb:N`, `mb:N` or `gb:N`, rounded up to 64 KB | `mb:2` |
| `ELFO_SANDBOX` | `0` no isolation, `1` Job Object only, otherwise AppContainer plus Job for `run <image>` | Unset |
| `ELFO_LIMIT_MEMORY` | Memory limit of the container, in bytes (see [Isolation](isolation.md)) | half the RAM, per process |
| `ELFO_LIMIT_PROCESSES` | Maximum active processes, for the Job Object | 256 |
| `ELFO_NO_TRAMP` | If set (any value), disables jump stubs for `syscall` and `fs:` accesses | Unset |
| `ELFO_NO_FSGSBASE` | If set (any value), emulates `fs:` accesses instead of using the FS register | Unset |
| `ELFO_HUB` | Base URL for `search` | `https://hub.docker.com` |
| `ELFO_CACHE_FRONTEND` | Dockerfile frontend of a build with `--cache-from`/`--cache-to`; `off` keeps the builder and cache format of Elfo | `docker/dockerfile:1.29.0` |
| `LOADER_TRACE` | If set, prints `[trace]` lines to stderr; `calls` prints only a count and the time of each system call | Unset |
| `ELFO_DUMP` | At exit, writes the RAM file system as a layer tar to the given file. Used by Dockerfile `RUN`. | Unset |
| `ELFO_KEEP_TEMP` | If set (any value), a start leaves alone the layer files that older versions left in `%TEMP%` | Unset |
| `ELFO_API_TRACE` | If set, `elfo api` prints each BuildKit request to stderr | Unset |
| `ELFO_GUI_TRACE` | If set, the X11 server of `--gui` prints the X errors it returns to stderr | Unset |

For `run <image>`, the manifest (`mem_limit`, `pids_limit`, `deploy.resources.limits`) sets the two limit variables. See [Isolation](isolation.md).

### Compose variables

`COMPOSE_FILE`, `COMPOSE_PATH_SEPARATOR`, `COMPOSE_ENV_FILES`, `COMPOSE_DISABLE_ENV_FILE`, `COMPOSE_PROFILES`, `COMPOSE_PROJECT_NAME` and `COMPOSE_PARALLEL_LIMIT`. See [Compose](compose.md).

### Internal variables

The loader sets these for its own child processes. Do not set them by hand.

| Variable | Used for |
| --- | --- |
| `ELFO_SANDBOX_CHILD` | Marks the sandboxed child |
| `ELFO_CHANNEL` | Broker pipe handles (request, reply, folder) |
| `ELFO_PACKAGE` | Handles of the memory sections carrying the image and manifest |
| `ELFO_NETWORK` | Network kind: `bridge`, `none`, `internal`, `host` |
| `ELFO_CTL` | The container's control folder |
| `ELFO_ID` | Registry id of the running container |
| `ELFO_NAME` | Container name (also keys anonymous volumes) |
| `ELFO_SERVICE`, `ELFO_PROJECT` | Compose service and project |
| `ELFO_SUPERVISED` | Marks a run under the restart supervisor |
| `ELFO_TEE_LOG` | Makes a foreground run copy its output to the container log |
| `ELFO_ATTACH` | Pipe, number of clients to wait for and window size of a container whose output is followed from its first byte |
| `ELFO_LIMIT_CPU_RATE`, `ELFO_LIMIT_CPU_WEIGHT`, `ELFO_LIMIT_CPUSET`, `ELFO_CGROUP` | CPU and memory limits taken from the manifest |
| `ELFO_OOM_WAKE` | Handle of the event that wakes the OOM killer |
| `ELFO_TEE_ROTATE`, `ELFO_TEE_QUIET` | Log rotation; output only to the log (detached container) |
| `ELFO_PIDSLOT`, `ELFO_PIDNS`, `ELFO_IPCNS` | Process number and shared PID and IPC namespaces |
| `ELFO_HOSTNAME`, `ELFO_PORTS` | Default hostname; ports picked by the first process |
| `ELFO_TTY` | The container has a simulated terminal (`-t`) |

All `ELFO_*` variables and `LOADER_TRACE` are removed from the guest's environment.

## ELFO_HOME layout

See [Storage](storage.md#elfo_home-layout) for the table of files and folders.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 to 255 | The guest's exit status (`exit & 0xff`) |
| 128 + n | The guest died from signal `n` |
| 137 | A container whose process disappeared without reporting or whose loader was killed from outside, one killed by the health supervisor, or a process killed by the OOM killer (128 + 9) |
| 125 | `run` was refused or the container could not start, or `create` got options that make no sense |
| 126, 127 | `run`: the program may not be executed, or is not found |
| 1 | A loader error. The message is printed as `[loader] <message>` on stderr. One that Docker has too is printed in Docker's words: `Error response from daemon: <message>`, or the message alone if it is of Docker's client. |
| 2 | Usage error |

## Command overview

| Form | Meaning |
| --- | --- |
| `loader <program> [args...]` | Run a Linux ELF file |
| `elfo build ...` | Build an image |
| `elfo run ...` | Run an image |
| `elfo api` | Serve the Docker Engine API |
| `elfo compose ...` | Compose commands |
| `loader <docker command> ...` | `exec`, `attach`, `diff`, `export`, `cp`, `create`, `start`, `stop`, `restart`, `kill`, `rm`, `ps`, `inspect`, `logs`, `wait`, `pause`, `unpause`, `top`, `stats`, `port`, `rename`, `update`, `events`, `volume`, `network`, `system`, `version`, `info`, `prune`, `images`, `tag`, `rmi`, `save`, `load`, `pull`, `import`, `history`, `commit`, `login`, `logout`, `push`, `search` |

Aliases: `image ls` and `image list` are `images`, `image rm` is `rmi`, `image inspect`, `image prune`, `container ls` (`ps`), `container rm` (`rm`), `buildx build` and `builder build` (`build`), and `builder prune`.
