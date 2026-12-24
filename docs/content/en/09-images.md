---
title: Images
section: Guides
---

# Images

An Elfo image is an OCI or `docker save` tar. This page covers how to build, store, move and run images.

## The store

Images live in `ELFO_HOME\images` as `<name:tag>.tar`. Names without a tag get `:latest`. Each tar has a `.name` file and a `.meta` file that caches the image ID and size, so listing is quick. Running an image also creates `<name:tag>.flat`, a copy with the layers uncompressed, which containers map.

## Building from a root file system

```powershell
elfo build <rootfs> <compose.yml> -o <image.tar>
```

This form is used when there are exactly two loose arguments. The folder becomes the image file system. The Compose file supplies the entrypoint or command (one is required). The command prints `[loader] image <output>: <n> entries`.

## Building from a Dockerfile

```powershell
elfo build [OPTIONS] <context>
```

The Dockerfile is `Dockerfile` or `dockerfile` in the context; `-f -` reads it from stdin. Without `-t` or `-o` the image stays with no name (`<none>`), as in Docker. A successful build prints `writing image sha256:<id>` and `naming to <name>`.

Contexts: a folder, a tar file, `-` (a tar on stdin), an http(s) tarball, or a git URL (needs `git` on the `PATH`; `#ref:subdir` is supported).

### Options

| Option | Meaning |
| --- | --- |
| `-t, --tag` | Name the image |
| `-f, --file` | Dockerfile path |
| `-o, --output` | `type=local` (also a bare folder: the files), `type=tar` (the files in a tar; `-` is stdout), `type=oci` and `type=docker` with `dest=` (the image in a tar), `type=image` and `type=registry` (`name=`, `push=true`), `type=cacheonly` |
| `--target` | Build stage to stop at |
| `--build-arg` | Build argument. An empty value reads the host environment. |
| `--label` | Add a label |
| `--platform` | Only `linux/amd64` variants are accepted; others are an error |
| `--secret` | `id=`, `src=` or `source=`, `env=` |
| `--ssh id[=pipe\|key,...]` | The SSH agent of `RUN --mount=type=ssh`: its named pipe; without one, `SSH_AUTH_SOCK` or the Windows OpenSSH agent. Key files (RSA, ECDSA or Ed25519, without a passphrase, as in Docker) are served by an agent of the build's own |
| `--build-context name=value` | A named context: a folder, a git repository or tarball URL, `docker-image://ref` or `oci-layout://folder[:tag][@digest]` |
| `--allow` | `security.insecure` (`RUN --security=insecure` runs privileged), `device` (`RUN --device`, see [CDI devices](08-containers.md#cdi-devices)) and `network.host` |
| `--iidfile` | Write the image ID to a file |
| `--no-cache`, `--no-cache-filter stage` | Run every `RUN` again, or those of the named stages |
| `--check`, `--call=check\|outline\|targets` | The build checks of BuildKit (same rule names and `# check=skip=...;error=true`), the arguments, secrets and agents of the target, or the stages, without building; a build lists the warnings at its end |
| `--cache-from`, `--cache-to` | `type=registry` (`ref=`), `type=local` (`src=`, `dest=`, an OCI image layout), `type=s3` (`bucket=`, `region=`, `endpoint_url=`), `type=azblob` (`account_url=`, `secret_access_key=`), `type=gha` (inside GitHub Actions), `type=inline` (also `--build-arg BUILDKIT_INLINE_CACHE=1`); `mode=max`, `tag=`, `ignore-error=true` |
| `--provenance`, `--sbom`, `--attest` | Attestations in the image index, as BuildKit makes them: SLSA provenance (`mode=min` by default for an image kept or pushed, `mode=max`, `version=v0.2`) and the SBOM of a scanner image (`docker/buildkit-syft-scanner`, or `generator=`); a `local` output gets `provenance.json` and `sbom.spdx.json` |
| `--network`, `--add-host`, `--shm-size`, `--ulimit` | Apply to each `RUN`; `RUN --network=none` too |
| `--pull`, `-q`, `--push`, `--progress` | As in Docker |

The memory and CPU options (`-m`, `--cpu-*`, `--cpuset-*`) are ignored silently, as BuildKit ignores them, and so are `--cgroup-parent`, `--isolation`, `--security-opt`, `--squash`, `--compress` and `--builder`.

### Build cache

What each `RUN`, `COPY`, `ADD`, `WORKDIR` and `VOLUME` changes is kept in `ELFO_HOME\buildcache` and reused while everything before it is the same: the base image, the instructions, the content of the copied files, the build arguments and the `run` options; a reused step shows `CACHED`. Secrets are not part of it, as in Docker. The image is as old as its last step that was done, so a build that comes entirely from the cache gives the same image and `--no-cache` a newer one. `builder prune` (`--filter until=24h`, `--filter id=`, `--filter type=`, `--keep-storage 1GB`) and `system prune` remove it, and `system df` shows its size.

The same cache travels with `--cache-to` and `--cache-from`: to a registry, to a folder, to S3 or Azure Blob, or inside the image (`inline`). As in Docker, `mode=min` (the default) carries the steps whose layer is in the image and `mode=max` every step. It is BuildKit's own format with BuildKit's keys, so a cache written by one is used by the other. For that, a build with one of these caches makes its steps with the Dockerfile frontend `docker/dockerfile:1.29.0`, pulled once, as with a `# syntax=` line. `ELFO_CACHE_FRONTEND` names another one, and `off` keeps the builder of Elfo and a cache format of its own, which is also what happens when the image cannot be pulled. A step whose key cannot be derived exactly is run again and is not exported (see [compatibility](13-compatibility.md)).

### Supported instructions

`FROM` (with stages and `--platform`), `ARG`, `ENV`, `WORKDIR`, `USER`, `CMD`, `ENTRYPOINT`, `SHELL`, `RUN` (including `--mount` for secrets and heredocs), `COPY` and `ADD` (with `--chown`, `--chmod`, `--link`, `--exclude`, `--parents`; `ADD` takes URLs and git sources), `HEALTHCHECK`, `EXPOSE`, `LABEL`, `VOLUME`, `STOPSIGNAL`, `MAINTAINER` and `ONBUILD`.

An unknown instruction stops the build with `unknown instruction: X`. `FROM scratch` works, and other base images are taken from the store or pulled.

`RUN` executes `elfo run <image>` for the current stage with `ELFO_SANDBOX=0`, because the build acts as root. A step ends with its first process, as in Docker: what it left in the background is killed, and a step whose process dies fails the build with its exit code.

!!! note "Layers"
    Each instruction that changes the file system makes a layer, as in Docker. Only the stages the target needs are built. `RUN --mount` takes the types `bind`, `cache` (kept between builds, with `sharing`), `secret` (also `env=`, `required`, `mode`, `uid`, `gid`), `ssh` (also `required`, `mode`, `uid`, `gid`) and `tmpfs`.

    A `# syntax=` line (or the `BUILDKIT_SYNTAX` build argument) naming another frontend works as in BuildKit: the image runs as a container, asks the gateway API (`moby.buildkit.v1.frontend.LLBBridge`) over its standard input and output, and what it asks for in LLB is solved here: images, client folders, git and HTTP sources, commands with their mounts, file actions, merges, diffs, nested definitions, and the containers it starts to run processes in (`NewContainer`, `ExecProcess`, with secrets as variables, terminals and their resizing). That includes the Dockerfile frontend of Docker (`# syntax=docker/dockerfile:1`, `:1-labs`): the image is pulled once and runs; a Dockerfile without the line is built by the builder of Elfo.

### .dockerignore

`.dockerignore` is supported, including negations and `**`. A `COPY` whose source is ignored fails with an error that says it is ignored by `.dockerignore`.

## Running an image

```powershell
elfo run <image> [-f compose.yml] [args...]
elfo run -f compose.yml [args...]
```

An existing file path is used as is; otherwise the name is looked up in the store. `run` and `create` pull a missing image (`--pull missing` by default); with `-f`, the `pull_policy` of the Compose file applies. If the image defines neither `Entrypoint` nor `Cmd` and you pass no arguments, the command fails.

`run` reads multi-layer OCI and `docker save` images (including distroless ones), applies `.wh.*` whiteouts, and decompresses gzip and zstd layers.

### Effective configuration

Elfo reads only these fields from the image config: `Entrypoint`, `Cmd`, `Env`, `WorkingDir`, `User`, `Healthcheck`, `Volumes`, `StopSignal` and `ExposedPorts` (used by `-P`). Limits come from Compose or the `run` flags.

Compose wins over the image:

- If Compose sets an `entrypoint`, the image's `Cmd` is discarded.
- If Compose sets neither, the image's values are used.
- The environment starts with the image's variables, and Compose values override them.

Warnings found while building the manifest are printed as `[loader] warning: ...`.

## Moving images

| Command | Behavior |
| --- | --- |
| `pull NAME[:TAG\|@DIGEST]` | Downloads through Windows WinHTTP (TLS and proxy come from Windows). Picks the `linux/amd64` manifest from an index, verifies the SHA-256 of each blob and prints Docker's output, ending with the `Digest:` and `Status:` lines. With `-q` it prints only the reference. |
| `push NAME[:TAG]` | Pushes to a registry. `-a` pushes all tags of a repository. |
| `load [-i file] [-t name] [-q]` | Loads a tar. Names come from `RepoTags` or the OCI `ref.name` annotation, or `-t`; an image with none stays untagged and prints `Loaded image ID: sha256:<id>`. |
| `save`, `import`, `tag`, `rmi`, `history`, `commit`, `images`, `image inspect`, `image prune` | As in Docker; `save` writes the archive of Docker 25 (an OCI image layout with `manifest.json`) |
| `login`, `logout` | Credentials are stored in `ELFO_HOME\auth.json` (base64 `auths`). Docker Hub aliases map to `registry-1.docker.io`. |
| `search` | Queries Docker Hub. `ELFO_HUB` overrides the base URL (used by the tests). |

An image with no name (`<none>`) is left by a `build`, `load`, `import` or `commit` without one, and by a name that moves to another image; `images -f dangling=true` lists them, they are run and removed by ID, and `image prune` deletes those no container uses (`-a`: every image no container uses).

`builder prune` removes the [build cache](#build-cache).
