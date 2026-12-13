---
title: Compose
section: Guides
---

# Compose

`loader compose` implements the Docker Compose command line and the Compose file format. This page covers how Elfo reads files, names things, and what it adds or rejects.

## Usage

```powershell
loader compose [-f FILE]... [-p NAME] [--env-file F] [--profile P] [--project-directory D] [--dry-run] COMMAND
```

Commands: `up`, `down`, `ps`, `logs`, `exec`, `run`, `config`, `ls`, `start`, `stop`, `restart`, `kill`, `rm`, `pause`, `unpause`, `top`, `port`, `events`, `images`, `cp`, `create`, `wait`, `version`, `build`, `pull`, `push`, `scale`, `watch`, `attach`, `commit`, `export`, `stats`, `volumes`.

Global flags that take a value: `-f/--file`, `-p/--project-name`, `--env-file`, `--profile`, `--project-directory`, `--ansi`, `--progress`, `--parallel`. Switches: `--dry-run`, `--compatibility`, `--all-resources`, `--verbose`, `--no-ansi`. `--parallel`, `--ansi`, `--compatibility` and `--all-resources` are accepted but output is plain text. An unknown flag fails with `unknown flag: X`.

## Finding files

Without `-f`, Elfo searches the current folder and its parents for `compose.yaml`, `compose.yml`, `docker-compose.yaml` or `docker-compose.yml`, plus an override file (`compose.override.*` or `docker-compose.override.*`).

| Variable | Meaning |
| --- | --- |
| `COMPOSE_FILE` | List of files. Separator is `COMPOSE_PATH_SEPARATOR`, default `;`. |
| `COMPOSE_ENV_FILES` | Env files |
| `COMPOSE_DISABLE_ENV_FILE` | `1` or `true` disables the default `.env` |
| `COMPOSE_PROFILES` | Active profiles |
| `COMPOSE_PROJECT_NAME` | Project name |

## Project name

In order of precedence: `-p`, `COMPOSE_PROJECT_NAME`, the top-level `name:`, then a name derived from the folder (lowercased, keeping `a-z`, `0-9`, `-` and `_`, trimming leading `-` or `_`; `elfo` if nothing is left). A valid name starts with a lowercase letter or digit and contains only lowercase letters, digits, `-` and `_`.

Resources are named like Docker: containers `<project>-<service>-<n>`, networks `<project>_<name>` (default `<project>_default`), volumes `<project>_<name>`. The standard `com.docker.compose.*` labels are set (`project`, `service`, `container-number`, `config-hash`, `oneoff`, `project.working_dir`, `project.config_files`, `version`, `depends_on`). A service whose configuration hash changed is recreated.

## Elfo extension keys

| Key | Where | Meaning |
| --- | --- | --- |
| `cache` | Long-form bind volume | Write-back cache; see [Storage](storage.md#the-cache-extension) |
| `x-elfo-index`, `x-elfo-project` | Service (internal) | Network index and project, set by `run` and Compose |
| `x-elfo-warnings` | Service (internal) | Carries warnings from `run` |

Other `x-*` keys are ignored.

## Strictness

A key that Elfo does not handle is rejected with an error. It is never silently ignored. The top-level `version` is ignored. Any other unknown top-level key is an error, and `models` and `provider` are not supported.

Most keys of the Compose specification behave as in Docker, simulated by the loader where Windows has nothing equivalent (see [Isolation](isolation.md) and [Containers](containers.md)). The ones that still have no effect print a warning:

| Key | Why |
| --- | --- |
| `use_api_socket` | Elfo has no Docker API socket |
| `pid: host` | Windows processes are not Linux processes |
| `ipc: host`, `ipc: container:x` | Each container has its own IPC |
| `volumes.bind.*`, `volumes.tmpfs.size`/`mode`, `tmpfs` options | No mount namespaces; the folder lives in memory |
| Network options such as `ipam` or `driver_opts` | Addresses are `127.77.0.n` |
| `uid`, `gid`, `mode` of `secrets` and `configs` | Not applied |
| `deploy.restart_policy.delay`/`window`, `deploy.resources.limits.devices`, `reservations.cpus`/`devices` | Not applied |
| Some `build.*` keys | No BuildKit |

Other rules:

- `init: true` runs the program as pid 2 under `docker-init`.
- `platform` must be `linux/amd64` or `linux/x86_64`.
- `logging.driver` other than `json-file`, `local` or `none` warns and falls back to `json-file`.
- `working_dir` must be absolute.
- `pids_limit: -1` means unlimited; otherwise a positive integer.
- `deploy` honors `replicas`, `resources.limits` (memory, pids and cpus) and `restart_policy`. Swarm-only keys are ignored.
- Volume options `bind.propagation`, `bind.selinux`, `bind.recursive` and `volume.nocopy` warn. `bind.create_host_path: false` fails if the path does not exist.
- `pull_policy` accepts `always`, `never`, `missing`, `if_not_present`, `build`, `daily`, `weekly` and `every_*`.

## depends_on and hooks

`depends_on` supports `service_started`, `service_healthy` and `service_completed_successfully`, and `required`. Cycles and undefined or disabled services are errors. `post_start` and `pre_stop` hooks are supported.

## Profiles

A service with `profiles` runs only when a profile is active: through `--profile`, `COMPOSE_PROFILES`, or by naming the service on the command line.

## develop.watch

`compose watch`, or `up --watch` (`-w`), watches the paths in each service's `develop.watch` and applies the rule's action.

| Key | Meaning |
| --- | --- |
| `action` | `sync`, `rebuild`, `restart`, `sync+restart` or `sync+exec` |
| `path` | Watched path |
| `target` | Absolute path in the container. Required for the `sync` actions. |
| `ignore`, `include` | Globs relative to the watched path |
| `initial_sync` | Sync once at start |
| `exec` | Command, required for `sync+exec` |

The watcher polls every 500 ms, comparing modification time and size, and does not follow symlinks. If no selected service has `develop.watch` rules, `watch` fails with "none of the selected services is configured for watch (develop.watch)". When it starts it prints "watch enabled".

## Example session

```powershell
loader compose -f compose.yml -p proj up -d
loader compose -f compose.yml -p proj ps
loader compose -f compose.yml -p proj logs
loader compose -f compose.yml -p proj down
```

For differences from Docker Compose that are not covered here, see [Compatibility](compatibility.md).
