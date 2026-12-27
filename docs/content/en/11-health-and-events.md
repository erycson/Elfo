---
title: Health, restarts and events
section: Guides
---

# Health, restarts and events

## Health checks

A health check comes from a Dockerfile `HEALTHCHECK`, a Compose `healthcheck` or the `--health-*` flags of `run`.

| Setting | Default |
| --- | --- |
| `interval` | 30 s |
| `timeout` | 30 s |
| `start_period` | 0 |
| `retries` | 3 |
| `start_interval` | 5 s |

`test` forms: `NONE`, `CMD` and `CMD-SHELL` (run as `/bin/sh -c`). Durations accept `30s`, `1m30s`, `500ms`, `1.5h`, or a bare number meaning seconds. `start_interval` (`--health-start-interval`) is the interval between checks during the start period.

Each check runs in a hidden fork of the container, and its standard output and error are kept together. A timeout terminates the check, and a timeout or a failed fork counts as code -1. No check runs while the container is paused.

`inspect` (CLI and Engine API) shows the last 5 checks in `State.Health.Log`, as Docker does: `Start`, `End`, `ExitCode` and `Output` (the first 4096 bytes).

Statuses are `starting`, `healthy` and `unhealthy`. Failures count after the start period, or once the container has been healthy. `retries` consecutive failures make the container `unhealthy`.

The state is written to `elfo-health-<id>` in the container's control folder, and a `health_status: <status>` event is emitted when it changes.

## Restart policies

| Policy | Behavior |
| --- | --- |
| `no`, `none` or empty | No restart |
| `always` | Restart whenever the container exits |
| `unless-stopped` | Same as `always` |
| `on-failure[:max]` | Restart on a non-zero exit, up to `max` times |

When the policy is not "never" and the variable `ELFO_SUPERVISED` is not set, a supervisor re-runs the container with `ELFO_SUPERVISED=1`. It waits with exponential backoff, starting at 100 ms and doubling up to 60 s. The wait resets to 100 ms after the container has run for 10 s. Each restart prints `[loader] container exited with <code>; restarting`. The supervisor stops when the container has been stopped with `stop` or `kill`, or on Ctrl+C.

`RestartCount` in `inspect` is how many times the policy started the container again since it was last started by hand. A container whose loader is killed from outside (Task Manager) ends with 137, which `on-failure` counts as a failure.

With a restart policy, an `unhealthy` container is killed: all processes receive `SIGKILL`, the loader waits 2 s and exits with code 137, and the supervisor restarts it. Without a policy the container is only marked `unhealthy`, as in Docker.

## Stopping

`stop` sends the container's stop signal (default `SIGTERM`, or `STOPSIGNAL` / `stop_signal` / `--stop-signal`) to pid 1 alone (with `--init`, `docker-init` hands it to the program). A pid 1 without a handler for it ignores it. The grace period is 10 s unless `stop_grace_period` or `--stop-timeout` sets another; afterward the tree is terminated. See [Containers](containers.md#stopping).

## Events

Every state change is appended as a JSON line to `ELFO_HOME\events.jsonl`. Read them with `loader events` or `elfo system events`.

Fields: `status`, `id`, `Type` (`container`, `image`, `volume` or `network`), `Action`, `Actor` (`ID`, `Attributes`), `scope` (always `local`), `time`, `timeNano`, and `from` for containers.

| Type | Actions |
| --- | --- |
| container | `create`, `destroy`, `start`, `stop`, `die`, `kill`, `restart`, `pause`, `unpause`, `rename`, `update`, `exec_create`, `exec_start`, `exec_die` (with `exitCode`), `exec_detach`, `attach`, `detach`, `top`, `copy`, `export`, `commit`, `health_status: <status>` |
| image | `tag`, `delete`, `save`, `import`, `push`, `load`, `pull` |
| volume, network | create, remove and related actions from the `volume` and `network` commands |

## Logs

A container's output is appended to `containers\<name>\log` on every start, that of a foreground `run` too. `logs` reads it, and writes to standard error what the container wrote there. Compose offers `compose logs`.
