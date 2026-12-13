---
title: Docker 兼容性
section: 参考
---

# Docker 兼容性

Elfo 遵循 Docker 的行为。本页列出已经一致的部分,以及因 Windows 没有对应机制而仍有差异的部分。

## 与 Docker 行为一致

- 前台 `run` 会写入容器日志。
- `pull` 输出与 Docker 相同,并保存 registry digest(`RepoDigests`)。
- 匿名卷是真正的卷:出现在 `volume ls` 中,`rm` 后保留,`rm -v` 或 `--rm` 时删除。
- CPU 限制(`--cpus`、`--cpu-period/--cpu-quota`、`--cpu-shares`、`--cpuset-cpus`,以及 Compose 的 `cpus`、`cpu_percent`、`cpu_shares`、`cpuset`)通过 Job Object 生效。

## 同样与 Docker 一致

- `-P` 发布镜像暴露的端口，UDP 端口和 `host_ip` 也会生效。
- 内存、CPU、pids、ulimits、共享内存和 I/O 速率限制都会生效，`update` 可以在容器运行时修改它们。swap、OOM 和块 I/O 权重只做校验和上报，不做强制（见[隔离](isolation.md)）。
- capability、组、sysctl、`init`、固定 IP 与 MAC、namespace 模式、设备和 `--sig-proxy`:见[容器](containers.md)。
- `--ansi`、`--compatibility`、`--all-resources`、`--parallel` 和 `config --no-*` 标志按[容器](containers.md)中的说明工作。

## 仍有差异

- `pid: host`（或 `container:x`）以及与主机或其他容器共享 IPC 没有效果。
- `use_api_socket` 没有效果：不存在 Docker API socket。
- `--parallel` 从不同时启动服务；结果相同，只是启动更慢。
- 内存限制针对每个进程，而不是整个容器。
- 只有一个终端（`pts/0`）：程序无法通过 `/dev/ptmx` 创建伪终端。
- 挂载选项（`volumes.bind.*`、tmpfs 的 `size`/`mode`）、网络选项（`--subnet`、`ipam`）以及 secrets 和 configs 的 `uid`/`gid`/`mode` 不会应用。
- `deploy.restart_policy.delay`/`window` 和设备预留不会应用。
- 构建没有缓存，并忽略 BuildKit、网络和资源相关标志。
- `run` 忽略 `--pull`、`--log-driver`、`--log-opt`、`--cidfile`、`--detach-keys` 和 `--health-start-interval`。
- `logs --since/--until` 不过滤，`logs -t` 显示打印时间。
- `update` 不能修改由 Compose 创建的容器，`credential_spec` 会被拒绝。
