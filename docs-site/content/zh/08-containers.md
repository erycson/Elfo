---
title: 容器
section: 指南
---

# 容器

本页涵盖容器生命周期中 Elfo 与 Docker 不同的部分。命令名称和大多数标志与 Docker 一致，因此这里只列出差异。

## 记录与注册表

Elfo 没有守护进程。状态以文件形式存放在 `ELFO_HOME` 下：

- `containers\<name>\spec` 和 `state` 是 `key=value` 文件。`state` 保存 `id`、`image`、`created`、`started`、`finished`、`exit` 和 `command`。`spec` 保存 `file`、`service`、`project`、`rm`、`networks` 和 `index`。容器的输出位于 `containers\<name>\log`。
- 正在运行的容器会注册在 `run\<pid>` 中，其中 pid 是容器最外层的进程。该文件包含名称、停止信号、宽限期、已停止和已暂停标记、控制文件夹、子进程以及健康检查字段。
- 一个机器范围的互斥体 `Local\elfo-registry-lock` 保护注册表更新。
- 如果某个已注册的进程已不存在，其记录会以退出码 137 关闭。

## 名称与 id

- id 是 12 位十六进制数字：名称和时间的 FNV 哈希。
- 没有 `--name` 时，Elfo 会生成形如 `adjective_noun` 的名称，例如 `brave_elf`。
- 名称不能为空，也不能包含 `/`、`\` 或 `:`。使用已被占用的名称会报错。
- 接受容器参数的命令可以接受名称、id、唯一的 id 前缀，或正在运行容器的 pid。

## 启动

带有 Docker 选项的 `loader run IMAGE [args]`（第一个参数以 `-` 开头且不是 `-f`）会创建记录和一个单服务的 Compose 文件（`compose.json`，服务名为 `app`），然后运行它。

- 在前台时，输出显示到终端，同时也追加到容器日志中。
- 使用 `-d` 以及 `start` 时，Elfo 会把 `loader run -f <compose.json>` 作为分离的进程启动（新的进程组，尽可能隐藏），其 stdout 和 stderr 追加到日志中。日志会在多次重启之间持续累积。
- `--rm` 会在容器退出时将其删除。

每个 Docker 标志要么被映射，要么被接受但无效果，要么报错：

- 映射到 Compose 键：`-d`、`--name`、`-e/--env`、`--env-file`、`-p/--publish`、`--expose`、`-v/--volume`、`--mount`、`--tmpfs`、`--network/--net`、`--network-alias`、`-h/--hostname`、`--domainname`、`-u/--user`、`-w/--workdir`、`--entrypoint`、`--restart`、`--health-*`、`--no-healthcheck`、`-m/--memory`、`--pids-limit`、`--add-host`、`--dns*`、`-l/--label`、`--label-file`、`--stop-signal`、`--stop-timeout`、`--read-only`、`--privileged`、`--init`。
- 被接受并给出无效果警告的：依赖内核 namespace、cgroup 或设备的标志，例如 `--cpu-shares`、`--cpuset-cpus`、`--memory-swap`、`--device`、`--ipc`、`--pid`、`--uts`、`--cgroup-parent`、`--gpus`、`--mac-address`、`--platform`、`--ip`。
- 被静默接受的：`-i`、`-t`、`--sig-proxy`、`--oom-kill-disable`、`--disable-content-trust`，以及少数带值但被忽略的标志，例如 `--pull`、`--log-driver`、`--log-opt`、`--cidfile`。
- 未知标志会以 `unknown option: X (see `loader run --help`)` 终止。

`-P` 会警告镜像端口不会被自动发布。`--network` 接受 `none`、`host`、`bridge` 和 `default`，或已存在的用户网络的名称。

`-p` 接受 `[ip:]host:container[/tcp|udp]`;TCP 与 UDP 是各自独立的表,`ip` 限定主机端口监听的地址。

## 停止

`stop` 会在注册表中写入一个 `stopped` 标记，并在容器的控制文件夹中写入一个包含信号编号的控制文件 `elfo-ctl-<id>`。容器中的控制线程每 250 ms 轮询该文件夹，取到该文件后向容器中的每个进程发送信号，第一个进程（init）最后。信号默认为 15，或为容器的 `stop_signal`。在宽限期（默认 10 s，或 `stop_grace` 的值）之后，进程树会被终止。

| 命令 | 说明 |
| --- | --- |
| `stop -t N -s SIG` | 宽限期和信号 |
| `kill [-s SIG]` | 默认信号为 9。`SIGKILL` 会立即结束容器并将其标记为已停止。其他信号会不带宽限期地发送给第一个进程。 |
| `restart` | `stop` 之后执行 `start` |
| `rm [-f] [-v] [-l]` | 正在运行的容器需要 `-f`，它会以 0 的宽限期停止容器 |
| `pause` / `unpause` | 挂起和恢复整个进程树 |
| `rename` | 不允许用于正在运行的容器 |
| `wait` | 每 100 ms 轮询一次并打印退出码 |
| `logs` | `-f`、`--tail/-n`、`-t`、`--since`、`--until`、`--details`。使用 `-t` 时，时间戳是打印的时间，而不是写入的时间。 |
| `update` | 仅限 `--restart`、`-m/--memory`、`--pids-limit` 和 `--cpus`，在下次启动时生效。来自 Compose 文件的容器会失败，并提示 "belongs to a Compose file: edit the file instead"。 |

## 控制通道

`exec` 需要正在运行的容器;`cp`、`diff`、`export` 和 `commit` 也可作用于已停止的容器,基于保存的可写层(见下文)。

1. 客户端写入 `elfo-op-<id>-<n>.req`，即一个 JSON 请求。
2. 容器的控制线程把它重命名为 `.run`，并启动一个请求线程。
3. 该线程把结果写入 `.out` 和 `.err` 文件，最后写入 `.exit`。

请求类型有 `exec`、`cp-out`、`cp-in`、`diff` 和 `dump`。容器会记住它的环境变量、工作目录和用户，并把它们应用到由 `exec` 启动的进程。

与 Docker 的差异：

- 与 Docker 一样,`top` 和 `attach` 需要正在运行的容器。可写层保存在容器记录中(`layer.tar` 与 `layer.changes`):容器结束时、运行期间每隔几秒、以及 `stop` 或 `kill` 强制结束之前都会保存。
- `exec -i` 与 `exec -t` 的行为与 Docker 一致:`-i` 在命令运行期间持续传入 stdin,`-t` 为命令提供模拟终端(`-it` 要求输入是控制台,否则报 `the input device is not a TTY`)。
- 匿名卷会随其容器一同消失。

## 相关命令

`ps`、`inspect`、`top`、`stats`、`port`、`events`、`volume`、`network`、`system`、`version`、`info`、`images`、`tag`、`rmi`、`save`、`import`、`history`、`commit`、`login`、`logout`、`push`、`search`、`prune`、`image prune`、`builder prune` 和 `create` 均已实现。`--format` 接受 Go 模板的一个子集（字段路径、`json`、`index`、`join`、`len`、`lower`、`upper`、`title`、`split`、比较、`if`、`range`、`with` 以及 `table` 前缀）。

`loader version` 和 `loader info` 将平台报告为 `linux/amd64`，存储驱动为 `elfo-ram`，隔离为 `appcontainer`。
