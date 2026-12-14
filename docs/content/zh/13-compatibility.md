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
- `run`（带选项）和 `create` 会拉取缺失的镜像，`logs --since/--until` 按写入时间过滤，`update` 也适用于 Compose 创建的容器。
- 伪终端（`/dev/ptmx`）、容器之间的 `pid` 和 `ipc` 共享，以及在 `stop` 之后保留的可写层。

## 同样与 Docker 一致

- `-P` 发布镜像暴露的端口，UDP 端口和 `host_ip` 也会生效。
- 内存、CPU、pids、ulimits、共享内存和 I/O 速率限制都会生效，`update` 可以在容器运行时修改它们。内存限制作用于整个容器并带有 OOM killer，`--memory-swap` 设置 RAM 加 swap 的总量。`mem_swappiness`、`mem_reservation` 和块 I/O 权重只做校验和上报，不做强制（见[隔离](isolation.md)）。
- capability、组、sysctl、`init`、固定 IP 与 MAC、namespace 模式、设备和 `--sig-proxy`:见[容器](containers.md)。
- `--ansi`、`--compatibility`、`--all-resources`、`--parallel` 和 `config --no-*` 标志按[容器](containers.md)中的说明工作。

## 仍有差异

- `use_api_socket` 没有效果：不存在 Docker API socket。
- `--parallel` 只限制镜像拉取：服务逐个启动。
- 内存限制每 10 到 50 ms 检查一次，而不是由内核执行，因此用量可能短暂超出。
- `volumes.bind.propagation`/`selinux`/`recursive` 会被接受，但不改变任何东西。
- secrets 和 configs 的 `uid`/`gid`/`mode` 以及网络 `driver_opts` 不会应用，`network connect --ip` 等选项没有效果。
- `deploy.restart_policy.delay`/`window` 和设备预留不会应用。
- 构建没有缓存，并忽略 BuildKit、网络和资源相关标志。
- `credential_spec` 会被拒绝。
