---
title: 健康检查、重启与事件
section: 指南
---

# 健康检查、重启与事件

## 健康检查

健康检查来自 Dockerfile 的 `HEALTHCHECK`、Compose 的 `healthcheck`，或 `run` 的 `--health-*` 标志。

| 设置 | 默认值 |
| --- | --- |
| `interval` | 30 s |
| `timeout` | 30 s |
| `start_period` | 0 |
| `retries` | 3 |
| `start_interval` | 5 s |

`test` 的形式：`NONE`、`CMD` 和 `CMD-SHELL`（以 `/bin/sh -c` 运行）。时长接受 `30s`、`1m30s`、`500ms`、`1.5h`，或者表示秒的纯数字。`start_interval`（`--health-start-interval`）是启动期内两次检查之间的间隔。

每次检查都在容器的一个隐藏 fork 中运行，其标准输出和标准错误会一起保存。超时会终止该检查，超时或 fork 失败都计为代码 -1。容器暂停期间不运行检查。

`inspect`（CLI 和 Engine API）像 Docker 一样在 `State.Health.Log` 中显示最近 5 次检查：`Start`、`End`、`ExitCode` 和 `Output`（前 4096 字节）。

状态有 `starting`、`healthy` 和 `unhealthy`。失败在启动期之后，或在容器曾经健康之后才开始计数。连续 `retries` 次失败会使容器变为 `unhealthy`。

状态被写入容器控制文件夹中的 `elfo-health-<id>`，并在其变化时发出 `health_status: <status>` 事件。

## 重启策略

| 策略 | 行为 |
| --- | --- |
| `no`、`none` 或为空 | 不重启 |
| `always` | 只要容器退出就重启 |
| `unless-stopped` | 与 `always` 相同 |
| `on-failure[:max]` | 以非零退出时重启，最多 `max` 次 |

当策略不是 "never" 且未设置变量 `ELFO_SUPERVISED` 时，会有一个 supervisor 以 `ELFO_SUPERVISED=1` 重新运行容器。它以指数退避等待，从 100 ms 开始，每次翻倍，最多到 60 s。容器运行 10 s 之后，等待时间重置为 100 ms。每次重启都会打印 `[loader] container exited with <code>; restarting`。当容器被 `stop` 或 `kill` 停止，或按下 Ctrl+C 时，supervisor 会停止。

`inspect` 中的 `RestartCount` 是自上次手动启动以来重启策略再次启动容器的次数。加载器被从外部结束（任务管理器）的容器以 137 结束，`on-failure` 将其计为失败。

设置了重启策略时，`unhealthy` 的容器会被杀死：所有进程都会收到 `SIGKILL`，加载器等待 2 s 并以退出码 137 退出，然后 supervisor 将其重启。没有策略时，容器只会被标记为 `unhealthy`，与 Docker 一致。

## 停止

`stop` 会把容器的停止信号（默认 `SIGTERM`，或 `STOPSIGNAL` / `stop_signal` / `--stop-signal`）只发送给 pid 1（使用 `--init` 时由 `docker-init` 转交给程序）。没有相应处理函数的 pid 1 会忽略它。宽限期为 10 s，除非 `stop_grace_period` 或 `--stop-timeout` 另行设置；之后进程树会被终止。参见[容器](containers.md)。

## 事件

每次状态变化都会以 JSON 行的形式追加到 `ELFO_HOME\events.jsonl`。使用 `loader events` 或 `elfo system events` 读取。

字段：`status`、`id`、`Type`（`container`、`image`、`volume` 或 `network`）、`Action`、`Actor`（`ID`、`Attributes`）、`scope`（始终为 `local`）、`time`、`timeNano`，以及容器的 `from`。

| 类型 | Action |
| --- | --- |
| container | `create`、`destroy`、`start`、`stop`、`die`、`kill`、`restart`、`pause`、`unpause`、`rename`、`update`、`exec_create`、`exec_start`、`exec_die`（带 `exitCode`）、`exec_detach`、`attach`、`detach`、`top`、`copy`、`export`、`commit`、`health_status: <status>` |
| image | `tag`、`delete`、`save`、`import`、`push`、`load`、`pull` |
| volume、network | 来自 `volume` 和 `network` 命令的 create、remove 及相关 action |

## 日志

容器的输出在每次启动时追加到 `containers\<name>\log`，前台 `run` 的输出也一样。`logs` 会读取它，并把容器写到标准错误的内容写到标准错误。Compose 提供 `compose logs`。
