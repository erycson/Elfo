# Docker / Docker Compose compatibility checklist

Reference versions (surveyed 2026-12-12): Docker Engine/CLI 29.10.x, Docker Compose 5.8.x
(Compose Specification). Legend: `[x]` done, `[ ]` to do, `[n/a]` has no meaning for a
loader that runs without a Linux kernel (reason given; the key is accepted and ignored with a
warning, never silently).

Elfo is a loader, so the command is `loader`; the Docker commands below map onto
`loader <command>` and `loader compose <command>`.

## A. Compose file: top level

- [x] `services` (one service)
- [x] `services` (many services, one project: containers `<project>-<service>-<n>`, labels `com.docker.compose.*`)
- [x] `networks` (`internal`, several, per-service membership, aliases)
- [x] `volumes` (named volumes, `external`, `name`, `labels`, `driver_opts`; project volumes removed by `down -v`)
- [x] `configs`, `secrets` (file / environment / content sources, mounted read-only; build secrets)
- [x] `name` (project name), `include`, `x-*` extensions, YAML anchors/merge keys
- [x] `version` (obsolete, ignored)
- [x] Interpolation `${VAR}`, `${VAR:-d}`, `${VAR-d}`, `${VAR:?e}`, `${VAR?e}`, `${VAR:+r}`, `$$`
- [x] `.env` file and `COMPOSE_*` variables, `--env-file`, `--project-name`, `--project-directory`, `-f` (several files, merge, `!reset`, `!override`)
- [x] `extends`, `profiles` (`--profile`, `COMPOSE_PROFILES`; naming a service enables its profile)

## B. Compose: `services.<name>`

Identity and process
- [x] image, command, entrypoint, working_dir, user, environment, restart, healthcheck
- [x] env_file, container_name, hostname, domainname, labels, stop_signal, stop_grace_period; `init` accepted with a warning
- [x] build (context, dockerfile, dockerfile_inline, args, target, no_cache, tags, labels, secrets, additional_contexts, cache_from; BuildKit-only keys warn)
- [x] pull_policy, platform, scale, deploy.replicas, attach (`up --attach/--no-attach`)
- [x] depends_on (started, healthy, completed_successfully)
- [x] lifecycle hooks: post_start, pre_stop
- [n/a] tty, stdin_open (no terminal device yet: accepted, warned), runtime, gpus, use_api_socket

Networking
- [x] ports (short/long), network_mode none|host|bridge, networks (internal)
- [x] networks (several, aliases), service-name resolution between services (`/etc/hosts` + virtual IPs 127.77.0.n),
- [x] network_mode service:<x> (same networks and address as the other service)
- [x] extra_hosts, dns, dns_search, expose, dns_opt, links, external_links
- [n/a] mac_address, ipc, pid, uts, cgroup, userns_mode, isolation (no kernel namespaces)

Storage
- [x] volumes (short/long: bind, volume, tmpfs), tmpfs, Elfo `cache` extension
- [x] volumes_from, configs, secrets, read_only, shm_size
- [n/a] storage_opt, volume.bind.propagation/selinux, consistency

Resources
- [x] mem_limit, pids_limit
- [x] deploy.resources.limits (memory/pids; cpus accepted with a warning: no cgroups), mem_reservation, cpus, ulimits
- [n/a] cpu_shares/period/quota/rt, cpuset, memswap, oom_*, blkio_config, devices, device_cgroup_rules

Security
- [x] cap_add/cap_drop, privileged, security_opt, group_add, sysctls (accepted and recorded; AppContainer is the boundary)

Other
- [x] develop.watch (sync / rebuild / restart / sync+restart / sync+exec; polling every 0.5 s, `include`, `ignore`, `initial_sync`)
- [n/a] deploy placement/update_config/rollback_config/mode/endpoint_mode (Swarm only), models

## C. `docker compose` commands

- [x] up (-d, --build, --no-build, --pull, --force-recreate, --no-recreate, -V, --scale, --wait, --wait-timeout, --abort-on-container-exit, --abort-on-container-failure, --exit-code-from, --remove-orphans, --no-deps, --no-start, --attach/--no-attach, --watch, -t, service list); a changed service is recreated (config hash)
- [x] down (-v, --rmi, --remove-orphans, -t, service list)
- [x] ps (-a, -q, --format, --services, --status, --orphans), logs (-f, --tail, -t, --index, --no-log-prefix), exec, run, config (all `--services/--volumes/--networks/--profiles/--images/--hash/--environment/--format/-o` options), ls
- [x] start, stop, restart, kill, rm, pause, unpause, top, port, events, images, cp, create, wait, version, stats, attach, commit, export, volumes, scale, watch
- [x] build, pull, push
- [x] global: `-f` (repeatable), `-p`, `--env-file`, `--profile`, `--project-directory`, `--dry-run`, `--progress`, `--ansi`, `--parallel`, `--compatibility`, `--all-resources`

## D. `docker` engine commands

Containers
- [x] run (image + compose manifest), ps, inspect, stop
- [ ] run flags: -d, --name, --rm, -e/--env-file, -p/-P, -v/--mount, --tmpfs, --network, --hostname,
      -u, -w, --entrypoint, --restart, --health-*, --memory, --pids-limit, --ulimit, --add-host, --dns,
      --label, --init, --stop-signal, --stop-timeout, --read-only, --cap-add/drop, --privileged, -i/-t
- [x] create, start, restart, kill, rm, pause, unpause, wait, logs, exec, top, stats, port, cp, diff,
      rename, update, attach, commit, export, events, container prune
- [n/a] --device, --cpu-*, --blkio-*, --cgroup-*, --ipc/--pid/--uts, --runtime, --gpus, --oom-*

Images
- [x] build (Dockerfile), load, pull, images
- [x] build flags: --no-cache, --pull, --platform, --label, --secret, --progress, -q, --network, --add-host
- [x] push, save, import, tag, rmi, history, inspect, image prune, search
- [n/a] --ssh, --cache-from/to, --provenance, --sbom (BuildKit exporters)

Volumes, networks, system
- [x] volume create/ls/inspect/rm/prune, network create/ls/inspect/rm/connect/disconnect/prune
- [x] system df/info/prune/events, `version`, `info`, global flags (`--config`, `-D`, `-l`)
- [n/a] context, TLS flags (no remote daemon)

## E. Dockerfile

- [x] FROM (stages, --platform), RUN, CMD, ENTRYPOINT, COPY, ADD (local), ENV, ARG, LABEL, EXPOSE,
      VOLUME, USER, WORKDIR, SHELL, STOPSIGNAL, HEALTHCHECK, multi-stage
- [x] ADD URL / git, COPY --chown/--chmod/--link/--exclude, RUN --mount, heredocs, predefined ARGs (TARGETARCH, ...)
- [x] ONBUILD effect, `.dockerignore` (negations, `**`), parser directives, `COPY --parents`, effective STOPSIGNAL, copy-up of image content into new volumes

## Differences from Docker

Closed (now behave like Docker): foreground `run` writes the container log; `pull` prints the Docker
output and keeps the registry digest (`RepoDigests`); anonymous volumes are real volumes (listed by
`volume ls`, kept by `rm`, removed by `rm -v` / `--rm`); CPU limits (`--cpus`, `--cpu-period/quota`,
`--cpu-shares`, `--cpuset-cpus`, Compose `cpus`, `cpu_percent`, `cpu_shares`, `cpuset`) are applied
through the Job Object.

Still different:

- `cp`, `exec`, `diff`, `commit`, `top`, `attach` work only on a running container (a stopped container has no writable layer on disk).
- `exec -i` reads all of stdin before it starts the command; `exec -t` is ignored (no terminal device).
- Networks share one table of published ports; UDP and `host_ip` are not told apart.
- `volume update` has no meaning (`[n/a]`).
- Memory limits are per process; the other cgroup keys (blkio, pids per cgroup, devices, namespaces, fixed IPs) have no Windows equivalent and are accepted with a warning.
- `--parallel`, `--ansi`, `--compatibility`, `--all-resources` are accepted; output is always plain.
- `config --no-interpolate/--no-normalize/--no-path-resolution/--no-consistency/--resolve-image-digests` are accepted with a warning: the model is always resolved.

## Audit

- Every flag of `docker run` / `docker create` is accepted; those that need kernel features (cgroup limits, devices, namespaces, fixed IPs) warn that they have no effect.
