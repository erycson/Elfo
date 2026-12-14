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
loader build <rootfs> <compose.yml> -o <image.tar>
```

This form is used when there are exactly two loose arguments. The folder becomes the image file system. The Compose file supplies the entrypoint or command (one is required). The command prints `[loader] image <output>: <n> entries`.

## Building from a Dockerfile

```powershell
loader build [OPTIONS] <context>
```

The Dockerfile is `Dockerfile` or `dockerfile` in the context; `-f -` reads it from stdin. You need `-t name` or `-o output`, otherwise the command fails with "build needs -t name or -o output". A successful build prints `writing image sha256:<id>` and `naming to <name>`.

Contexts: a folder, a tar file, `-` (a tar on stdin), an http(s) tarball, or a git URL (needs `git` on the `PATH`; `#ref:subdir` is supported).

### Options

| Option | Meaning |
| --- | --- |
| `-t, --tag` | Name the image |
| `-f, --file` | Dockerfile path |
| `-o, --output` | Output; types `tar`, `oci`, `local`, `docker`, `image` |
| `--target` | Build stage to stop at |
| `--build-arg` | Build argument. An empty value reads the host environment. |
| `--label` | Add a label |
| `--platform` | Only `linux/amd64` variants are accepted; others are an error |
| `--secret` | `id=`, `src=` or `source=`, `env=` |
| `--build-context name=path` | Additional named contexts |
| `--iidfile` | Write the image ID to a file |
| `--no-cache`, `--pull`, `-q`, `--push`, `--progress` | As in Docker |

These are accepted with a warning and ignored: `--network`, `--add-host`, `--ssh`, `--cache-from`, `--cache-to`, `--shm-size`, `--ulimit`, `-m`, `--memory-swap`, `--cpu-*`, `--cpuset-*`, `--cgroup-parent`, `--isolation`, `--security-opt`, `--squash`, `--compress`, `--provenance`, `--sbom`, `--attest`, `--builder`, `--call` and `--no-cache-filter`.

### Supported instructions

`FROM` (with stages and `--platform`), `ARG`, `ENV`, `WORKDIR`, `USER`, `CMD`, `ENTRYPOINT`, `SHELL`, `RUN` (including `--mount` for secrets and heredocs), `COPY` and `ADD` (with `--chown`, `--chmod`, `--link`, `--exclude`, `--parents`; `ADD` takes URLs and git sources), `HEALTHCHECK`, `EXPOSE`, `LABEL`, `VOLUME`, `STOPSIGNAL`, `MAINTAINER` and `ONBUILD`.

An unknown instruction stops the build with `unknown instruction: X`. `FROM scratch` works, and other base images are taken from the store or pulled.

`RUN` executes `loader run <image>` for the current stage with `ELFO_SANDBOX=0`, because the build acts as root.

!!! note "Single layer"
    Each stage's file system is held in memory. The result is always a single-layer image.

### .dockerignore

`.dockerignore` is supported, including negations and `**`. A `COPY` whose source is ignored fails with an error that says it is ignored by `.dockerignore`.

## Running an image

```powershell
loader run <image> [-f compose.yml] [args...]
loader run -f compose.yml [args...]
```

An existing file path is used as is; otherwise the name is looked up in the store. `run` without `-f` and `create` pull a missing image (`--pull missing` by default); the forms with `-f` use only the local store. If the image defines neither `Entrypoint` nor `Cmd` and you pass no arguments, the command fails.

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
| `load [-i file] [-t name] [-q]` | Loads a tar. Names come from `RepoTags` or the OCI `ref.name` annotation, or `-t`. With no name at all it fails: "the image carries no name: use load <tar> -t name[:tag]". |
| `save`, `import`, `tag`, `rmi`, `history`, `commit`, `images`, `image inspect`, `image prune` | As in Docker |
| `login`, `logout` | Credentials are stored in `ELFO_HOME\auth.json` (base64 `auths`). Docker Hub aliases map to `registry-1.docker.io`. |
| `search` | Queries Docker Hub. `ELFO_HUB` overrides the base URL (used by the tests). |

`builder prune` prints `Total:	0B`, because there is no build cache.
