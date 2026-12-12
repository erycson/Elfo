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

## 仍有差异(及原因)

- `cp`、`exec`、`diff`、`commit`、`top`、`attach` 需要容器正在运行:已停止的容器在磁盘上没有可写层。
- `exec -i` 会先读完 stdin 再启动命令;`exec -t` 被忽略(没有终端设备)。
- 网络共用一张已发布端口表;不区分 UDP 和 `host_ip`。
- `volume update` 没有意义(`[n/a]`)。
- 内存限制按进程计算。其他 cgroup 项(blkio、devices、namespaces、固定 IP)在 Windows 上没有对应机制,接受但会给出警告。
- `--parallel`、`--ansi`、`--compatibility`、`--all-resources` 被接受;输出始终为纯文本。
- `config --no-interpolate`、`--no-normalize`、`--no-path-resolution`、`--no-consistency`、`--resolve-image-digests` 被接受并给出警告:模型总是被完整解析。
