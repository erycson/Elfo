---
title: Containers
section: Guides
---

# Containers

This page covers the parts of the container lifecycle where Elfo differs from Docker. Command names and most flags match Docker, so only the differences are listed.

## Records and the registry

Elfo has no daemon. State lives in files under `ELFO_HOME`:

- `containers\<name>\spec` and `state` are `key=value` files. `state` holds `id`, `image`, `created`, `started`, `finished`, `exit` and `command`. `spec` holds `file`, `service`, `project`, `rm`, `networks` and `index`. The container's output is in `containers\<name>\log`.
- A running container is registered in `run\<pid>`, where the pid is the outermost process of the container. The file carries the name, stop signal, grace period, stopped and paused marks, the control folder, the child process and health fields.
- A machine-wide mutex, `Local\elfo-registry-lock`, protects registry updates.
- If a registered process is gone, its record is closed with exit code 137.

## Names and ids

- An id is 12 hex digits: an FNV hash of the name and the time.
- Without `--name`, Elfo generates an `adjective_noun` name such as `brave_elf`.
- A name must not be empty or contain `/`, `\` or `:`. A name in use is an error.
- Commands that take a container accept the name, the id, a unique id prefix, or the pid of a running container.

## Starting

`loader run IMAGE [args]` with Docker options (the first argument starts with `-` and is not `-f`) creates the record and a one-service Compose file (`compose.json`, service name `app`), then runs it.

- In the foreground, the output goes to the terminal and is also appended to the container log.
- With `-d`, and with `start`, Elfo launches `loader run -f <compose.json>` as a detached process (new process group, hidden when possible), with stdout and stderr appended to the log. The log keeps accumulating over restarts.
- `--rm` removes the container when it exits.

Every Docker flag is either mapped, accepted with no effect, or an error:

- Mapped to Compose keys: `-d`, `--name`, `-e/--env`, `--env-file`, `-p/--publish`, `--expose`, `-v/--volume`, `--mount`, `--tmpfs`, `--network/--net`, `--network-alias`, `-h/--hostname`, `--domainname`, `-u/--user`, `-w/--workdir`, `--entrypoint`, `--restart`, `--health-*`, `--no-healthcheck`, `-m/--memory`, `--pids-limit`, `--add-host`, `--dns*`, `-l/--label`, `--label-file`, `--stop-signal`, `--stop-timeout`, `--read-only`, `--privileged`, `--init`.
- Accepted with a warning that they have no effect: flags that depend on kernel namespaces, cgroups or devices, for example `--cpu-shares`, `--cpuset-cpus`, `--memory-swap`, `--device`, `--ipc`, `--pid`, `--uts`, `--cgroup-parent`, `--gpus`, `--mac-address`, `--platform`, `--ip`.
- Accepted silently: `-i`, `-t`, `--sig-proxy`, `--oom-kill-disable`, `--disable-content-trust`, and a few that take a value and are ignored such as `--pull`, `--log-driver`, `--log-opt`, `--cidfile`.
- An unknown flag stops with `unknown option: X (see `loader run --help`)`.

`-P` warns that image ports are not published automatically. `--network` accepts `none`, `host`, `bridge` and `default`, or the name of an existing user network.

`-p` takes `[ip:]host:container[/tcp|udp]`; TCP and UDP are separate tables, and the `ip` limits the address the host port listens on.

## Stopping

`stop` writes a `stopped` mark in the registry and a control file `elfo-ctl-<id>` containing the signal number into the container's control folder. A control thread in the container polls this folder every 250 ms, picks the file up and signals every process in the container, the first process (init) last. The signal is 15 by default, or the container's `stop_signal`. After the grace period, 10 s by default or the `stop_grace` value, the process tree is terminated.

| Command | Notes |
| --- | --- |
| `stop -t N -s SIG` | Grace period and signal |
| `kill [-s SIG]` | Default signal is 9. `SIGKILL` ends the container at once and marks it stopped. Other signals go to the first process without a grace period. |
| `restart` | `stop` followed by `start` |
| `rm [-f] [-v] [-l]` | A running container needs `-f`, which stops it with a grace period of 0 |
| `pause` / `unpause` | Suspend and resume the whole process tree |
| `rename` | Not allowed on a running container |
| `wait` | Polls every 100 ms and prints the exit code |
| `logs` | `-f`, `--tail/-n`, `-t`, `--since`, `--until`, `--details`. With `-t`, the timestamp is the time of printing, not the time of writing. |
| `update` | Only `--restart`, `-m/--memory`, `--pids-limit` and `--cpus`, applied at the next start. A container that came from a Compose file fails with "belongs to a Compose file: edit the file instead". |

## The control channel

`exec` needs a running container; `cp`, `diff`, `export` and `commit` also work on a stopped one, over the saved layer (see below).

1. The client writes `elfo-op-<id>-<n>.req`, a JSON request.
2. The container's control thread renames it to `.run` and starts a request thread.
3. The thread writes the result to `.out` and `.err` files and finally `.exit`.

Request kinds are `exec`, `cp-out`, `cp-in`, `diff` and `dump`. The container remembers its environment, working directory and user and applies them to processes started by `exec`.

Differences from Docker:

- `top` and `attach` need a running container, as in Docker. The writable layer is kept with the container record (`layer.tar` and `layer.changes`): it is saved when the container ends, every few seconds while it runs, and before `stop` or `kill` ends it by force.
- `exec -i` and `exec -t` work like Docker's: `-i` streams stdin while the command runs, `-t` gives the command a simulated terminal (with `-it` the input must be a console, otherwise: `the input device is not a TTY`).
- Anonymous volumes disappear with their container.

## Related commands

`ps`, `inspect`, `top`, `stats`, `port`, `events`, `volume`, `network`, `system`, `version`, `info`, `images`, `tag`, `rmi`, `save`, `import`, `history`, `commit`, `login`, `logout`, `push`, `search`, `prune`, `image prune`, `builder prune` and `create` are all implemented. `--format` accepts a subset of Go templates (field paths, `json`, `index`, `join`, `len`, `lower`, `upper`, `title`, `split`, comparisons, `if`, `range`, `with`, and the `table` prefix).

`loader version` and `loader info` report the platform as `linux/amd64`, the storage driver as `elfo-ram` and the isolation as `appcontainer`.
