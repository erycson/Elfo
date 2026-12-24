---
title: 镜像
section: 指南
---

# 镜像

Elfo 镜像是 OCI 或 `docker save` 的 tar 文件。本页介绍如何构建、存储、传输和运行镜像。

## 存储

镜像以 `<name:tag>.tar` 的形式存放在 `ELFO_HOME\images` 中。没有标签的名称会获得 `:latest`。每个 tar 都带有一个 `.name` 文件和一个缓存镜像 ID 与大小的 `.meta` 文件，因此列出镜像很快。运行镜像时还会生成 `<name:tag>.flat`，即各层解压后的副本，供容器映射。

## 从根文件系统构建

```powershell
elfo build <rootfs> <compose.yml> -o <image.tar>
```

当恰好有两个独立参数时使用这种形式。该文件夹成为镜像文件系统。Compose 文件提供 entrypoint 或 command（二者必须有其一）。该命令会打印 `[loader] image <output>: <n> entries`。

## 从 Dockerfile 构建

```powershell
elfo build [OPTIONS] <context>
```

Dockerfile 是上下文中的 `Dockerfile` 或 `dockerfile`；`-f -` 表示从 stdin 读取。不带 `-t` 和 `-o` 时，镜像与 Docker 一样保留为无名镜像（`<none>`）。构建成功会打印 `writing image sha256:<id>` 和 `naming to <name>`。

上下文可以是：文件夹、tar 文件、`-`（stdin 上的 tar）、http(s) tarball，或 git URL（需要 `PATH` 中有 `git`；支持 `#ref:subdir`）。

### 选项

| 选项 | 含义 |
| --- | --- |
| `-t, --tag` | 为镜像命名 |
| `-f, --file` | Dockerfile 路径 |
| `-o, --output` | `type=local`（单独的文件夹名也可以：文件本身）、`type=tar`（打包成 tar 的文件；`-` 表示 stdout）、带 `dest=` 的 `type=oci` 和 `type=docker`（tar 中的镜像）、`type=image` 和 `type=registry`（`name=`、`push=true`）、`type=cacheonly` |
| `--target` | 构建到哪个阶段为止 |
| `--build-arg` | 构建参数。值为空时读取主机环境变量。 |
| `--label` | 添加标签 |
| `--platform` | 仅接受 `linux/amd64` 的变体；其他会报错 |
| `--secret` | `id=`、`src=` 或 `source=`、`env=` |
| `--ssh id[=pipe\|密钥,...]` | `RUN --mount=type=ssh` 使用的 SSH agent：它的命名管道；不指定时使用 `SSH_AUTH_SOCK` 或 Windows 的 OpenSSH agent。密钥文件（RSA、ECDSA 或 Ed25519，与 Docker 一样不带口令）由构建自带的 agent 提供 |
| `--build-context name=value` | 命名上下文：文件夹、git 仓库或 tarball URL、`docker-image://ref` 或 `oci-layout://文件夹[:tag][@digest]` |
| `--allow` | `security.insecure`（`RUN --security=insecure` 以特权方式运行）、`device`（`RUN --device`，见 [CDI 设备](08-containers.md#cdi-设备)）和 `network.host` |
| `--iidfile` | 把镜像 ID 写入文件 |
| `--no-cache`、`--no-cache-filter 阶段` | 重新执行所有 `RUN`，或指定阶段的 `RUN` |
| `--check`、`--call=check\|outline\|targets` | BuildKit 的构建检查（规则名相同，支持 `# check=skip=...;error=true`）、目标阶段的参数、密钥和代理，或各阶段列表，均不执行构建；正常构建会在结束时列出警告 |
| `--cache-from`、`--cache-to` | `type=registry`（`ref=`）、`type=local`（`src=`、`dest=`，OCI image layout）、`type=s3`（`bucket=`、`region=`、`endpoint_url=`）、`type=azblob`（`account_url=`、`secret_access_key=`）、`type=gha`（在 GitHub Actions 中）、`type=inline`（也可用 `--build-arg BUILDKIT_INLINE_CACHE=1`）；`mode=max`、`tag=`、`ignore-error=true` |
| `--provenance`、`--sbom`、`--attest` | 像 BuildKit 一样在镜像索引中生成证明：SLSA provenance（保存或推送的镜像默认 `mode=min`，另有 `mode=max`、`version=v0.2`）以及由扫描器镜像生成的 SBOM（`docker/buildkit-syft-scanner` 或 `generator=`）；`local` 输出会得到 `provenance.json` 和 `sbom.spdx.json` |
| `--network`、`--add-host`、`--shm-size`、`--ulimit` | 作用于每个 `RUN`；`RUN --network=none` 也一样 |
| `--pull`、`-q`、`--push`、`--progress` | 与 Docker 相同 |

内存和 CPU 选项（`-m`、`--cpu-*`、`--cpuset-*`）会像 BuildKit 一样被静默忽略，`--cgroup-parent`、`--isolation`、`--security-opt`、`--squash`、`--compress` 和 `--builder` 也是如此。

### 构建缓存

每个 `RUN`、`COPY`、`ADD`、`WORKDIR` 和 `VOLUME` 所做的改动保存在 `ELFO_HOME\buildcache` 中，只要它之前的一切相同就会复用：基础镜像、指令、所复制文件的内容、构建参数和 `run` 选项；复用的步骤显示为 `CACHED`。与 Docker 一样，密钥不参与其中。镜像的时间是最后一个实际执行的步骤的时间：完全来自缓存的构建得到同一个镜像，`--no-cache` 得到更新的镜像。`builder prune`（`--filter until=24h`、`--filter id=`、`--filter type=`、`--keep-storage 1GB`）和 `system prune` 会删除它，`system df` 显示其大小。

同一份缓存可通过 `--cache-to` 和 `--cache-from` 传递：到 registry、到文件夹、到 S3 或 Azure Blob，或放在镜像内（`inline`）。与 Docker 一样，`mode=min`（默认）携带其层位于镜像中的步骤，`mode=max` 携带全部步骤。缓存的格式和键就是 BuildKit 自己的，因此一方写入的缓存可被另一方使用。为此，带这类缓存的构建用 Dockerfile 前端 `docker/dockerfile:1.29.0` 生成构建步骤（拉取一次），与使用 `# syntax=` 行一样。`ELFO_CACHE_FRONTEND` 可指定另一个前端，设为 `off` 则保留 Elfo 的构建器和它自己的缓存格式；当该镜像无法拉取时也是如此。键无法精确推导的步骤会重新执行且不会导出（见[兼容性](13-compatibility.md)）。

### 支持的指令

`FROM`（支持阶段和 `--platform`）、`ARG`、`ENV`、`WORKDIR`、`USER`、`CMD`、`ENTRYPOINT`、`SHELL`、`RUN`（包括用于 secret 的 `--mount` 和 heredoc）、`COPY` 和 `ADD`（支持 `--chown`、`--chmod`、`--link`、`--exclude`、`--parents`；`ADD` 接受 URL 和 git 源）、`HEALTHCHECK`、`EXPOSE`、`LABEL`、`VOLUME`、`STOPSIGNAL`、`MAINTAINER` 和 `ONBUILD`。

未知指令会以 `unknown instruction: X` 终止构建。`FROM scratch` 可用，其他基础镜像从存储中获取或拉取。

`RUN` 会针对当前阶段执行 `elfo run <image>`，并带有 `ELFO_SANDBOX=0`，因为构建以 root 身份进行。与 Docker 一样，步骤随其第一个进程结束：它留在后台的进程会被杀死；进程异常死亡的步骤会使构建以其退出码失败。

!!! note "分层"
    与 Docker 一样，每条修改文件系统的指令生成一层。只构建目标所需的阶段。`RUN --mount` 支持 `bind`、`cache`（在构建之间保留，支持 `sharing`）、`secret`（还支持 `env=`、`required`、`mode`、`uid`、`gid`）、`ssh`（还支持 `required`、`mode`、`uid`、`gid`）和 `tmpfs`。

    指定其他前端的 `# syntax=` 行（或构建参数 `BUILDKIT_SYNTAX`）与 BuildKit 中行为一致：该镜像作为容器运行，通过标准输入输出调用网关 API（`moby.buildkit.v1.frontend.LLBBridge`），它用 LLB 描述的内容在此求解：镜像、客户端目录、git 与 HTTP 源、带挂载的命令、文件操作、merge、diff、嵌套定义，以及它为运行进程而启动的容器（`NewContainer`、`ExecProcess`，支持以变量传入机密、终端及调整终端大小）。这也包括 Docker 的 Dockerfile 前端（`# syntax=docker/dockerfile:1`、`:1-labs`）：镜像拉取一次后运行；没有该行的 Dockerfile 由 Elfo 的构建器构建。

### .dockerignore

支持 `.dockerignore`，包括否定模式和 `**`。如果 `COPY` 的源被忽略，会失败并给出说明它被 `.dockerignore` 忽略的错误。

## 运行镜像

```powershell
elfo run <image> [-f compose.yml] [args...]
elfo run -f compose.yml [args...]
```

已存在的文件路径会被原样使用；否则会在存储中查找该名称。`run` 和 `create` 会拉取缺失的镜像（默认 `--pull missing`）；使用 `-f` 时以 Compose 文件的 `pull_policy` 为准。如果镜像既没有定义 `Entrypoint` 也没有定义 `Cmd`，并且你也没有传入参数，命令会失败。

`run` 可以读取多层 OCI 和 `docker save` 镜像（包括 distroless 镜像），应用 `.wh.*` whiteout，并解压 gzip 和 zstd 层。

### 有效配置

Elfo 只从镜像配置中读取这些字段：`Entrypoint`、`Cmd`、`Env`、`WorkingDir`、`User`、`Healthcheck`、`Volumes`、`StopSignal` 和 `ExposedPorts`（供 `-P` 使用）。限制来自 Compose 或 `run` 的标志。

Compose 优先于镜像：

- 如果 Compose 设置了 `entrypoint`，镜像的 `Cmd` 会被丢弃。
- 如果 Compose 两者都没有设置，则使用镜像的值。
- 环境变量以镜像的变量为起点，Compose 的值会覆盖它们。

构建 manifest 时发现的警告会以 `[loader] warning: ...` 的形式打印。

## 传输镜像

| 命令 | 行为 |
| --- | --- |
| `pull NAME[:TAG\|@DIGEST]` | 通过 Windows WinHTTP 下载（TLS 和代理由 Windows 提供）。从 index 中选取 `linux/amd64` manifest，校验每个 blob 的 SHA-256，并打印与 Docker 相同的输出，以 `Digest:` 和 `Status:` 行结束。使用 `-q` 时只打印引用。 |
| `push NAME[:TAG]` | 推送到 registry。`-a` 推送仓库的所有标签。 |
| `load [-i 文件] [-t 名称] [-q]` | 加载 tar。名称取自 `RepoTags`、OCI 的 `ref.name` 注解或 `-t`；没有任何名称的镜像保持无标签，并打印 `Loaded image ID: sha256:<id>`。 |
| `save`、`import`、`tag`、`rmi`、`history`、`commit`、`images`、`image inspect`、`image prune` | 与 Docker 相同；`save` 写出 Docker 25 的归档（带 `manifest.json` 的 OCI 镜像布局） |
| `login`、`logout` | 凭据存储在 `ELFO_HOME\auth.json` 中（base64 的 `auths`）。Docker Hub 的别名映射到 `registry-1.docker.io`。 |
| `search` | 查询 Docker Hub。`ELFO_HUB` 覆盖基础 URL（测试中使用）。 |

无名镜像（`<none>`）来自未指定名称的 `build`、`load`、`import` 或 `commit`，以及名称被移到另一个镜像上时；`images -f dangling=true` 列出它们，可按 ID 运行和删除，`image prune` 删除没有容器使用的无名镜像（`-a`：所有没有容器使用的镜像）。

`builder prune` 会删除[构建缓存](#构建缓存)。
