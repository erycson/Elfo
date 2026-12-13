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

- 内存、CPU、pids、ulimits、共享内存、swap、OOM 和块 I/O 限制都会生效,`update` 可以在容器运行时修改它们。
- capability、组、sysctl、`init`、固定 IP 与 MAC、namespace 模式、设备和 `--sig-proxy`:见[容器](containers.md)。
- `--ansi`、`--compatibility`、`--all-resources`、`--parallel` 和 `config --no-*` 标志按[容器](containers.md)中的说明工作。

## 仍有差异(及原因)

- `volume update` 没有意义(`[n/a]`)。
- `-P` 不会自动发布镜像的端口。
- `pid: host` 以及与主机或其他容器共享 IPC 没有效果:Windows 进程不是 Linux 进程。
- `use_api_socket` 没有效果:不存在 Docker API socket。
- `--parallel` 从不同时启动服务;结果与 Docker 相同,只是启动更慢。
