# Docker / Docker Compose compatibility checklist

Reference versions (surveyed 2026-12-12): Docker Engine/CLI 29.10.x, Docker Compose 5.8.x
(Compose Specification). Legend: `[x]` done, `[ ]` to do, `[n/a]` has no meaning for a
loader that runs without a Linux kernel (reason given; the key is accepted and ignored with a
warning, never silently).

Elfo is a loader, so the command is `loader`; the Docker commands below map onto
`loader <command>` and `loader compose <command>`.

## A. Compose file: top level

- [x] `services` (one service)
- [ ] `services` (many services, one project)
- [x] `networks` (`internal`, several, per-service membership, aliases)
- [ ] `volumes` (named volumes, `external`, `name`)
- [ ] `configs`, `secrets` (file / environment / content sources)
- [ ] `name` (project name), `include`, `x-*` extensions, YAML anchors/merge keys
- [x] `version` (obsolete, ignored)
- [ ] Interpolation `${VAR}`, `${VAR:-d}`, `${VAR-d}`, `${VAR:?e}`, `${VAR?e}`, `$$`
- [ ] `.env` file and `COMPOSE_*` variables, `--env-file`, `--project-name`, `-f` (several files, merge)
- [ ] `extends`, `profiles`

## B. Compose: `services.<name>`

Identity and process
- [x] image, command, entrypoint, working_dir, user, environment, restart, healthcheck
- [x] env_file, container_name, hostname, domainname, labels, stop_signal, stop_grace_period; `init` accepted with a warning
- [ ] build (context, dockerfile, dockerfile_inline, args, target, no_cache, tags, labels, ...)
- [ ] pull_policy, platform, scale, deploy.replicas, attach
- [x] depends_on (started, healthy, completed_successfully)
- [ ] lifecycle hooks: post_start, pre_stop
- [n/a] tty, stdin_open (no terminal device yet: accepted, warned), runtime, gpus, use_api_socket

Networking
- [x] ports (short/long), network_mode none|host|bridge, networks (internal)
- [x] networks (several, aliases), service-name resolution between services (`/etc/hosts` + virtual IPs 127.77.0.n),
- [ ] network_mode service:<x>
- [x] extra_hosts, dns, dns_search; [ ] expose, dns_opt, links, external_links
- [n/a] mac_address, ipc, pid, uts, cgroup, userns_mode, isolation (no kernel namespaces)

Storage
- [x] volumes (short/long: bind, volume, tmpfs), tmpfs, Elfo `cache` extension
- [ ] volumes_from, configs, secrets, read_only, shm_size
- [n/a] storage_opt, volume.bind.propagation/selinux, consistency

Resources
- [x] mem_limit, pids_limit
- [ ] deploy.resources.limits (memory/cpus/pids), mem_reservation, cpus, ulimits
- [n/a] cpu_shares/period/quota/rt, cpuset, memswap, oom_*, blkio_config, devices, device_cgroup_rules

Security
- [ ] cap_add/cap_drop, privileged, security_opt, group_add, sysctls (accepted and recorded; AppContainer is the boundary)

Other
- [ ] develop.watch (sync / rebuild / restart)
- [n/a] deploy placement/update_config/rollback_config/mode/endpoint_mode (Swarm only), models

## C. `docker compose` commands

- [ ] up (-d, --build, --force-recreate, --no-recreate, --scale, --wait, --abort-on-container-exit, --remove-orphans, service list)
- [ ] down (-v, --rmi, --remove-orphans, -t)
- [ ] ps (-a, --format, --services, --status), logs (-f, --tail, -t, --since), exec, run, config, ls
- [ ] start, stop, restart, kill, rm, pause, unpause, top, port, events, images, cp, create, wait, version
- [ ] build, pull, push

## D. `docker` engine commands

Containers
- [x] run (image + compose manifest), ps, inspect, stop
- [ ] run flags: -d, --name, --rm, -e/--env-file, -p/-P, -v/--mount, --tmpfs, --network, --hostname,
      -u, -w, --entrypoint, --restart, --health-*, --memory, --pids-limit, --ulimit, --add-host, --dns,
      --label, --init, --stop-signal, --stop-timeout, --read-only, --cap-add/drop, --privileged, -i/-t
- [ ] create, start, restart, kill, rm, pause, unpause, wait, logs, exec, top, stats, port, cp, diff,
      rename, update, attach, commit, export, events, container prune
- [n/a] --device, --cpu-*, --blkio-*, --cgroup-*, --ipc/--pid/--uts, --runtime, --gpus, --oom-*

Images
- [x] build (Dockerfile), load, pull, images
- [ ] build flags: --no-cache, --pull, --platform, --label, --secret, --progress, -q, --network, --add-host
- [ ] push, save, import, tag, rmi, history, inspect, image prune, search
- [n/a] --ssh, --cache-from/to, --provenance, --sbom (BuildKit exporters)

Volumes, networks, system
- [ ] volume create/ls/inspect/rm/prune, network create/ls/inspect/rm/connect/disconnect/prune
- [ ] system df/info/prune/events, `version`, `info`, global flags (`--config`, `-D`, `-l`)
- [n/a] context, TLS flags (no remote daemon)

## E. Dockerfile

- [x] FROM (stages, --platform), RUN, CMD, ENTRYPOINT, COPY, ADD (local), ENV, ARG, LABEL, EXPOSE,
      VOLUME, USER, WORKDIR, SHELL, STOPSIGNAL, HEALTHCHECK, multi-stage
- [ ] ADD URL / git, COPY --chown/--chmod/--link/--exclude, RUN --mount, heredocs, ONBUILD effect,
      .dockerignore completeness, parser directives, predefined ARGs (TARGETARCH, ...)

- [x] `compose up [-d] [--abort-on-container-exit]`, `down`, `stop`, `restart`, `ps`, `logs [-f] [--tail]`, `config`, `-f`, `-p`
