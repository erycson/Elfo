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

带有 Docker 选项的 `elfo run IMAGE [args]`（第一个参数以 `-` 开头且不是 `-f`）会创建记录和一个单服务的 Compose 文件（`compose.json`，服务名为 `app`），然后运行它。

- 在前台时，输出显示到终端，同时也追加到容器日志中。
- 前台的 `run` 是容器的一个客户端：在 `run -it` 中 `ctrl-p,ctrl-q`（或 `--detach-keys`）会离开容器，客户端消失后容器继续运行。没有 `-i` 时程序得不到输入。设置了重启策略时，`run` 在程序第一次运行结束时结束。
- `run` 以程序的状态结束。被拒绝或容器无法启动时以 125 结束，程序不允许执行时以 126 结束，找不到程序时以 127 结束。选项不合理的 `create` 以 125 结束。
- 短选项可以按任意顺序合并（`-di`、`-itv /a:/b`）。
- 使用 `-d` 以及 `start` 时，Elfo 会把 `elfo run -f <compose.json>` 作为分离的进程启动（新的进程组，尽可能隐藏），其 stdout 和 stderr 追加到日志中。日志会在多次重启之间持续累积。
- `--rm` 会在容器退出时将其删除；`run` 返回时记录已经删除，名称可以重新使用。与 Docker 一样，它不能和重启策略同时使用。
- 容器的第一个进程退出时，它在容器中遗留的进程会立即被杀死，与 Linux 对 PID namespace 的处理一致（`ELFO_SANDBOX=0` 时也一样）。

每个 Docker 标志要么被映射，要么被接受但无效果，要么报错：

- 映射到 Compose 键：`-d`、`--name`、`-e/--env`、`--env-file`、`-p/--publish`、`--expose`、`-v/--volume`、`--mount`、`--tmpfs`、`--network/--net`、`--network-alias`、`-h/--hostname`、`--domainname`、`-u/--user`、`-w/--workdir`、`--entrypoint`、`--restart`、`--health-*`、`--no-healthcheck`、`-m/--memory`、`--pids-limit`、`--add-host`、`--dns*`、`-l/--label`、`--label-file`、`--stop-signal`、`--stop-timeout`、`--read-only`、`--privileged`、`--init`、`--gui`。
- 与 Docker 一样实现或校验(见下文"安全、namespace 与设备选项"):`--cap-add/--cap-drop`、`--security-opt`、`--group-add`、`--sysctl`、`--init`、`--ip/--ip6/--link-local-ip/--mac-address`、`--ipc`、`--pid`、`--uts`、`--userns`、`--cgroupns`、`--cgroup-parent`、`--runtime`、`--isolation`、`--device`、`--device-cgroup-rule`、`--gpus`、`--storage-opt`、`--annotation`、`--volume-driver`、`--platform`、`--sig-proxy`、`--detach-keys`。
- 接受但无效果:`--disable-content-trust`;`-a`/`--attach` 的值会被忽略。`--pull`(默认 `missing`,另有 `always`、`never`)决定是否先下载镜像,`--cidfile` 把容器 id 写入文件,`--log-driver` 和 `--log-opt` 映射到 `logging`(`max-size`、`max-file`;`none` 不保留日志)。
- 未知标志会以 `unknown option: X (see `elfo run --help`)` 终止。

`-P` 将镜像暴露的端口发布到主机的空闲端口。`--network` 接受 `none`、`host`、`bridge`、`default` 和 `container:<名称或 id>`（另一个容器的网络），或已存在的用户网络的名称。

`-p` 接受 `[ip:]host:container[/tcp|udp]`;TCP 与 UDP 是各自独立的表,`ip` 限定主机端口监听的地址。

## 停止

`stop` 会在注册表中写入一个 `stopped` 标记，并在容器的控制文件夹中写入一个控制文件 `elfo-ctl-<id>`，每行一个信号编号，因此接连发送的信号（`kill`、`stop`）都会按顺序送达。容器中的控制线程在该文件夹发生变化时被唤醒（并且至少每 250 ms 检查一次），取到该文件后只向第一个进程（pid 1）发送信号，与 Docker 一致。信号默认为 15，或为容器的 `stop_signal`。在宽限期（默认 10 s，或 `stop_grace` 的值）之后，进程树会被终止。

pid 1 是容器 PID 命名空间的 init，处理方式与 Linux 相同（`pid_namespaces(7)`）：它没有安装处理函数的信号不起任何作用，无论该信号来自容器内部（`raise`、`kill 1`，包括通过 `exec`），还是来自 `kill -s` 和 `stop`。`SIGKILL` 和 `SIGSTOP` 只有从容器外部发送才有效（`elfo kill`、`elfo stop`、内存不足时的终止程序）；从内部发送会被丢弃，而 `kill` 仍返回 0。`kill -1` 永远不会作用于 pid 1。pid 1 自身的故障（真正的 `SIGSEGV`、`abort`）仍会使其结束。因此，没有 `SIGTERM` 处理函数的程序会让 `stop` 等满宽限期并以 137 结束；使用 `--init` 可避免这一点。直接运行的程序（`elfo ./prog`）同样是 pid 1，但 Ctrl+C 和关闭终端仍会结束它。

父进程已结束的进程会成为 pid 1（或其上最近的 `PR_SET_CHILD_SUBREAPER`）的子进程，与 Linux 相同：它结束时 pid 1 收到 `SIGCHLD`，并用 `wait` 回收它，即使它早已结束或由 `exec` 启动也一样。从不等待的程序会留下僵尸进程；使用 `--init` 时由 `docker-init` 回收它们。

| 命令 | 说明 |
| --- | --- |
| `stop -t N -s SIG` | 宽限期和信号 |
| `kill [-s SIG]` | 默认信号为 9。`SIGKILL` 会立即结束容器并将其标记为已停止。其他信号会不带宽限期地发送给第一个进程。 |
| `restart` | `stop` 之后执行 `start`；`--rm` 容器及其文件会保留，直到它自行退出时才删除 |
| `rm [-f] [-v] [-l]` | 正在运行的容器需要 `-f`，它会以 0 的宽限期停止容器 |
| `pause` / `unpause` | 暂停和恢复程序的所有线程。暂停的容器仍可被读取 `/proc`，并响应 `top` 和 `cp`；`exec`、`attach` 和 `start` 会被拒绝，健康检查不运行，`stop` 会先解除暂停以投递信号。`kill` 也是如此，除非容器有自己的停止信号（`--stop-signal`、`STOPSIGNAL`）而发送的是另一个信号：该信号会等到 `unpause` |
| `rename` | 运行中的容器也可以；其他容器按新名称找到它 |
| `wait` | 每 100 ms 轮询一次并打印退出码 |
| `logs` | `-f`、`--tail/-n`、`-t`、`--since`、`--until`。Elfo 记录每一行的写入时间，`-t` 和时间过滤使用该时间。容器写入标准错误的内容会输出到标准错误。`--details` 会被接受但没有效果。 |
| `update` | `--restart`、`-m`、`--memory-swap`、`--memory-reservation`、`--kernel-memory`、`--pids-limit`、`--cpus`、`-c`、`--cpu-period`、`--cpu-quota`、`--cpu-rt-*`、`--cpuset-*`、`--blkio-weight`。运行中的容器立即采用新限制。由 Compose 创建的容器同样适用。 |

## 控制通道

`exec` 需要正在运行的容器;`cp`、`diff`、`export` 和 `commit` 也可作用于已停止的容器,基于保存的可写层(见下文)。

1. 客户端写入 `elfo-op-<id>-<n>.req`，即一个 JSON 请求。
2. 容器的控制线程把它重命名为 `.run`，并启动一个请求线程。
3. 该线程把结果写入 `.out` 和 `.err` 文件，最后写入 `.exit`。

请求类型有 `exec`、`cp-out`、`cp-in`、`diff` 和 `dump`。容器会记住它的环境变量、工作目录和用户，并把它们应用到由 `exec` 启动的进程。

与 Docker 的差异：

- 与 Docker 一样,`top` 和 `attach` 需要正在运行的容器。`top` 按给定的 `ps` 选项显示程序的命令行（默认 `-ef`；也支持 `aux`，以及带列名列表的 `-o`、`-eo`）。PID 是容器内的 PID，与容器内 `ps` 显示的一致（第一个进程为 1），而不像 Docker 那样是主机的 PID：在这里主机的 PID 是 Windows 的，对程序没有意义。与 Docker 一样，`inspect` 的 `State.Pid` 是运行容器第一个程序的进程的 Windows PID；没有该进程时（已结束，或处于重启策略的两次运行之间）为 0。强制结束该进程会使容器以 137 结束，与 Docker 中来自外部的 `SIGKILL` 相同（`OOMKilled` 仍为 `false`）：重启策略将其视为失败，它写入的内容按下文所述保留。root 以外的用户显示为数字。可写层保存在容器记录中(`layer.tar` 与 `layer.changes`):容器结束时、运行期间每隔几秒、以及 `stop` 或 `kill` 强制结束之前都会保存。被强制结束的加载器（任务管理器、崩溃）不会丢失任何内容：位于它之上、与它一起持有内存中文件的启动器会写出该层。如果启动器也被结束，则保留最后一次保存的内容，因此最后几秒的写入会丢失。在 AppContainer 之外，保存中的文件位于 `ELFO_HOME\layers`，每次启动都会删除已结束运行的文件。旧版本遗留在 `%TEMP%` 中的文件，只有同时满足以下条件才会删除：文件名中的编号不属于任何进程；早于本机上次启动或超过 24 小时；本目录、默认目录以及 AppContainer 运行所指向的目录的注册表中都没有该次运行。
- `exec -i` 与 `exec -t` 的行为与 Docker 一致:`-i` 在命令运行期间持续传入 stdin,`-t` 为命令提供模拟终端(`-it` 要求输入是控制台,否则报 `the input device is not a TTY`)。
- `-t` 的终端（`run`、`exec`、`start -ai`、Compose 和 API）是容器中的单个对象，由其进程共享。设置（`stty`）、大小、会话和前台进程组都属于终端：子进程可以读取按键，编辑器退出后 shell 的设置会恢复。即使没有进程在读取，`^C`、`^\` 和 `^Z` 也会送达前台进程组；后台进程读取时会因 `SIGTTIN` 停止；窗口大小变化以 `SIGWINCH` 通知。终端由容器的启动进程持有，`run -it`、`start -ai` 和 `attach` 都是它的客户端：`ctrl-p,ctrl-q`（或 `--detach-keys`）分离后容器继续运行；关闭窗口也一样，除非第一个进程因 `run` 转发的 `SIGHUP` 而结束，与 Docker 相同。`--rm` 仍会在容器结束时将其删除。
- `attach` 把输入传给以 `-i` 创建的容器（使用 `--no-stdin` 时不传），容器有终端时把控制台置于原始模式，并以容器的状态码退出；用按键分离时以 0 退出。客户端的输入结束时，没有终端的容器只有在创建时已附加（`run -i`）才会关闭其输入，使用 `run -di` 时输入保持打开。客户端会一直显示输出直到容器结束，即使它自己的输入已经结束。不带 `-t` 的前台 `run` 和 `compose run` 同样只是客户端：其他客户端可以同时附加，客户端消失后容器继续运行。使用 `ELFO_SANDBOX=0` 和 `1` 时也是如此。
- `rm` 保留匿名卷；`rm -v` 和 `--rm` 删除它们。

## 安全、namespace 与设备选项

Elfo 没有内核,因此下面每个选项都在 loader 内部模拟,行为与 Docker 一致。无效的值会以 Docker 自己的消息报错。

| 选项(Compose 键) | 行为 |
| --- | --- |
| `--cap-add`、`--cap-drop`、`--privileged`(`cap_add`、`cap_drop`、`privileged`) | 真实的 capability 集合,起点是 Docker 的默认 bounding 集合。先应用 `--cap-drop`,再应用 `--cap-add`;接受 `ALL`。`capget`、`capset` 和 `prctl` 可用,`/proc/self/status` 显示 `CapInh`、`CapPrm`、`CapEff`、`CapBnd`、`CapAmb`。没有 `DAC_OVERRIDE`(`--cap-drop DAC_OVERRIDE` 或 `ALL`)时,root 与普通用户一样遵守文件权限;有 `DAC_READ_SEARCH` 时仍可读取所有文件和文件夹。没有 `CHOWN` 和 `FOWNER` 时,它只能修改属于自己的文件。未知名称会报错 `Unknown capability to add/drop: "X"`。 |
| `--security-opt`(`security_opt`) | `no-new-privileges` 会在 `/proc/self/status` 中设置 `NoNewPrivs`。接受 `seccomp`、`apparmor`、`label`、`systempaths` 和 `writable-cgroups`。其他值报错 `invalid --security-opt`。 |
| `--group-add`(`group_add`) | 名称在 `/etc/group` 中解析(错误:`Unable to find group X`),数字原样使用。这些组显示在 `/proc/self/status` 的 `Groups:` 中。 |
| `--sysctl`(`sysctls`) | 只允许 Docker 允许的键(`net.*`、`fs.mqueue.*`、`kernel.msg*`、`kernel.sem`、`kernel.shm*`);其他键报错 `sysctl "X" is not whitelisted`。值显示在 `/proc/sys` 中。除非容器是特权容器,否则写入 `/proc/sys` 会返回 `EROFS`。 |
| `--init`(`init`) | 程序作为 pid 2 运行在名为 `docker-init` 的 pid 1 之下。`/proc/1` 存在,程序的父进程是 1,发给 pid 1 的信号（`kill 1`、`kill -s`、`stop`）会转交给程序，程序像普通进程一样接收。从内部发给 pid 1 的 `SIGKILL` 和 `SIGSTOP` 不起任何作用。 |
| `--ip`、`--ip6`、`--link-local-ip`、`--mac-address`(`ipv4_address`、`ipv6_address`、`link_local_ips`、`mac_address`) | 在用户自定义网络上使用固定地址(在默认网络上 `run` 会报错 `user specified IP address is supported on user defined networks only`)。同一网络的其他容器可以访问它,容器能看到带有该 IP 和 MAC 的 `eth0`(`/proc/net`、`/sys/class/net/eth0`),`inspect` 也会显示。未指定 `--mac-address` 时,MAC 为 `02:42:` 加 IP。 |
| `--isolation`（`isolation`） | `default`：低特权 AppContainer（LPAC）。`compat`：普通 AppContainer（见[隔离](isolation.md)）。Docker 在 Windows 上的取值会被拒绝，与 Linux 上的 Docker 一致。 |
| `--ipc`、`--pid`、`--uts`、`--userns`、`--cgroupns`、`--cgroup-parent`、`--runtime` | 使用 Docker 的消息校验(`invalid IPC mode`、`invalid PID mode`、`unknown or invalid runtime name` 等),并由 `inspect` 显示。`--uts host` 使用 Windows 主机名。`pid: host` 和 `container:x` 在容器之间共享进程 namespace,`ipc` 模式 `shareable`、`host` 和 `container:x` 共享 SysV IPC、POSIX 队列和 `/dev/shm`。由进程表格式不同的 Elfo 版本启动的容器不参与：对它使用 `--pid container:x` 会被拒绝，`pid: host` 不包含它；请重启该容器。对内存结构不同的容器使用 `--ipc container:x` 同样会被拒绝。 |
| `--device`、`--device-cgroup-rule` | 接受来宾已有的设备(`/dev/null`、`zero`、`full`、`random`、`urandom`、`tty`、`console`、`ptmx`)。`/dev/snd` 让容器使用 Windows 的声音，包括麦克风(见[声音](#声音))。`/dev/input` 让容器使用游戏手柄(见[图形程序](#图形程序))。`/dev/dri` 把显卡交给它(见[显卡](#显卡))。Windows 文件或文件夹会挂载到容器路径。其他设备报错 `error gathering device information while adding custom device`。规则按 Docker 的格式检查。 |
| `--gpus` | 把 Windows 的显卡交给容器(见[显卡](#显卡))。驱动可省略或为 `nvidia`；其他驱动，或没有 Vulkan 的主机，会像 Docker 一样报 `could not select device driver ... with capabilities: [[gpu]]`。 |
| `--storage-opt` | 与 Docker 在不支持的主机上一样报错(`--storage-opt is supported only for overlay over xfs with 'pquota' mount option`)。 |
| `--annotation`、`--volume-driver`、`--platform` | 注解会被保存并由 `inspect` 显示。只有 `local` 卷驱动。平台必须是 `linux/amd64`。 |
| `--sig-proxy` | 客户端的信号会发送给容器的第一个进程，命令继续等待：Ctrl+C 为 `SIGINT`，Ctrl+Break 为 `SIGQUIT`，关闭窗口为 `SIGHUP`，与 Linux 相同（Docker 的 Windows 命令行发送 `SIGTERM`），Windows 会话结束为 `SIGTERM`。`run` 始终转发；`start -a` 和 `attach` 只对没有终端的容器转发，因为有终端时按键直接送达终端。使用 `--sig-proxy=false`（`run`、`attach`）时，Ctrl+C 只结束客户端（退出码 130），容器继续运行。 |
| `use_api_socket` | 把 Docker API socket 交给容器(见 [Docker API](#docker-api))。 |

### CDI 设备

与 Docker 一样，`--device vendor.com/class=name`（Compose 的 `devices` 和 `RUN --device` 中也可使用）会加入 [CDI](https://github.com/cncf-tags/container-device-interface) 规范列出的内容：环境变量、挂载、设备节点、用户组和 [hook](#cdi-hook)。规范是 `ELFO_HOME\etc\cdi` 和 `ELFO_HOME\var\run\cdi`（后者优先）中的 `.json` 和 `.yaml` 文件，`docker info` 会列出其中的设备。挂载的 `hostPath` 是 Windows 路径；设备节点须是 `--device` 接受的设备。没有规范时，`nvidia.com/gpu` 就是 `--gpus` 的显卡。构建中使用设备需要 `--allow device`，除非规范用 `org.mobyproject.buildkit.device.autoallow` 注解了它；没有提供者的设备会被忽略，除非标记为 `required`。

#### CDI hook

规范中的 `hooks` 会在 OCI 生命周期的各个节点运行，方式与 `runc` 为 Docker 运行它们一样：`prestart`、`createRuntime`、`createContainer`、`startContainer`、`poststart` 和 `poststop`，各自带有 `args`、`env` 和 `timeout`，并从输入读到 JSON 格式的容器状态。bundle 目录中有 `config.json`，包含 `root.path`、进程、主机名和注解。在启动前或刚启动后失败的 hook 会使启动失败并给出 hook 写出的内容，与任何启动失败一样(`run` 以 125 退出，`start` 以 1 退出，容器保持 `Created`，状态码 128)；`poststop` 失败只是警告。除 `startContainer` 的 `path` 指容器内路径外，其余都指宿主机路径；以 `/` 开头的路径位于 `ELFO_HOME` 之下。

- **Linux** 程序(ELF 或 `#!`)在容器内运行，此时 `root.path` 为 `/`，因此直接修改 rootfs(如 `nvidia-ctk` 处理链接、链接器缓存和权限)。
- **Windows** 程序在宿主机上运行。rootfs 位于内存中，所以它拿到 `root.path` 所指目录里的一份副本，它在那里所做的修改会写回容器。未声明 `env` 时继承 Elfo 的环境变量。Windows 不接受的文件名使用与 WSL 相同的替代字符，rootfs 中的链接不会复制。
- `poststop` 在 bundle 中的副本里看到容器结束时的 rootfs（如果容器在复制完成前就被杀死，则为空）。

## 图形程序

`run --gui`（Compose 键 `x-elfo-gui: true`）把 Linux 程序（Wayland 或 X11）的窗口显示为 Windows 窗口。无需 VNC，无需单独的 X 服务器，也无需安装任何东西：容器自带 Wayland 合成器和 X11 服务器，二者都是 Elfo 的一部分，`WAYLAND_DISPLAY`、`XDG_RUNTIME_DIR` 和 `DISPLAY=:0` 已经设置好（`exec` 中同样如此）。

```powershell
elfo run --gui my-image my-program
```

- 程序的每个窗口和弹出窗口都是一个 Windows 窗口，带 Windows 标题栏。鼠标、滚轮、键盘（使用 Windows 键盘布局，包括 AltGr）、调整大小（限于程序要求的最小和最大尺寸之内）、最大化和关闭均可用，程序自己的鼠标指针也可用。
- 在程序中复制的文本和图片会进入 Windows 剪贴板（图片为 `image/png`），在 Windows 中复制的内容也可以粘贴到程序里。与 Linux 一样，只有当程序的某个窗口拥有键盘焦点时，它才能读写剪贴板。
- 程序可以像在 Linux 上一样在自己的窗口之间拖放（XDND 和 `wl_data_device`），同一容器中的 Wayland 程序和 X11 程序之间也可以双向拖放。从 Windows 拖来的文件、文件夹和文本可以放到程序上。文件会复制到容器内的 `/tmp/.elfo-drop`，程序得到它们的 `file://` 地址。拖出程序窗口的拖动会变成 Windows 的拖动：文件复制到 `%USERPROFILE%\.elfo\drag`，可以放到桌面或任何 Windows 程序上。
- 合成器运行在沙箱内；只有绘制好的像素通过共享内存到达拥有窗口的进程。需要沙箱（`ELFO_SANDBOX=0` 时没有窗口）。
- 协议：`wl_compositor`、`wl_subcompositor`、`wl_shm`、`wl_seat`（指针和键盘）、`wl_output`、`wl_data_device_manager`（剪贴板）、`xdg_wm_base`、`xdg-decoration`。
- X11：核心协议（窗口、绘图、pixmap、事件、selection）、XKEYBOARD、XInput2（支持平滑滚动）、MIT-SHM、RENDER 和 BIG-REQUESTS 扩展，以及窗口管理器的职责，因此不需要另外的窗口管理器（镜像也可以运行自己的窗口管理器，见下文）。X 核心字体用 Windows 的 Consolas 绘制。X 程序同样可以使用 Windows 剪贴板。
- 游戏可以捕获鼠标：锁定或限制指针并读取相对移动（Wayland 的 `zwp_pointer_constraints_v1` 和 `zwp_relative_pointer_manager_v1`；X11 的 grab 和 XInput 2 原始移动）。切换到其他窗口（Alt+Tab）时 Windows 会释放鼠标。也支持以较低分辨率全屏显示（`wp_viewporter`、`xdg_output`）。
- 游戏手柄：使用 `--device /dev/input` 时，Windows 的手柄会以 evdev（`event0`..）和 joydev（`js0`..）设备出现在 `/dev/input` 中。Windows 通过 XInput 识别的手柄（Xbox 及兼容手柄）表现为 Xbox 360 手柄，支持震动。力反馈与内核一致：双马达手柄支持震动、周期效果和增益（按 Linux 在这类设备上的模拟方式）；HID PID 类的方向盘和摇杆支持其全部效果、增益和自动回中，与 `hid-pidff` 相同；程序关闭设备时效果结束。Switch Pro 手柄和 Joy-Con 按 `hid-nintendo` 的方式接管，带校准和 HD 震动。其他任何摇杆或手柄通过 HID 读取，保留自己的名称、ID、按键和轴，映射方式与 Linux 的 `hid-input` 相同；DualShock 4 和 DualSense 按 `hid-playstation` 的方式映射，支持震动。与这两个驱动一样，PlayStation 和 Switch 手柄还有第二个设备提供经过校准并带时间戳的加速度计和陀螺仪数据，PlayStation 手柄还有一个表示触摸板的多点触控设备；指示灯位于 `/sys/class/leds`（仅特权容器可写，因为 Docker 以只读方式挂载 `/sys`），电池位于 `/sys/class/power_supply`。与 Linux 一样，容器运行期间插入或拔出的手柄会在其中出现或消失（带 inotify 事件），`/sys/class/input` 中同样如此；读取已拔出的手柄返回 `ENODEV`。不加 `--gui` 也可使用。
- OpenGL（最高 4.5）在 Wayland、X11（GLX）和 EGL 上可用：Mesa 在容器内用处理器绘制（Alpine 安装 `mesa-dri-gallium`，Debian 安装 `libgl1-mesa-dri`）。
- 除非容器拥有[显卡](#显卡)，否则由处理器在共享内存中完成绘制。
- 已用 Alpine 的 `foot` 终端、`xterm`、`xclock`、`xeyes` 和 Elfo 自带的测试程序（`fixtures/musl/wayland.c` 和 `x11.c`）测试，并用 GTK 3、GTK 4、Qt 5（`keepassxc`，经 X11）和 Qt 6（`qterminal`）程序在 Wayland 和 X11 下测试。借助 SHAPE 扩展，非矩形窗口在 Windows 上保持其形状（`xeyes` 只显示眼睛），窗口不接收指针的地方，点击会落到它下面的内容上。

### 完整的桌面环境

当容器中的某个程序成为 X11 窗口管理器时（桌面环境就是如此），整个 X 屏幕会显示为一个无边框、与主屏幕同样大小的 Windows 窗口，由客户机的窗口管理器在其中放置、装饰和聚焦各个窗口。Alpine 的 XFCE 4 就是这样运行的：面板、菜单、桌面图标、终端、文件管理器，以及窗口的移动、最大化和关闭。

![Windows 上 Elfo 容器中运行的 Alpine XFCE](../../assets/xfce.jpg)

```dockerfile
FROM alpine:3.22
RUN apk add --no-cache xfce4 xfce4-terminal dbus dbus-x11 font-dejavu adwaita-icon-theme
RUN dbus-uuidgen --ensure=/etc/machine-id
ENV XDG_SESSION_TYPE=x11
CMD ["dbus-launch", "--exit-with-session", "startxfce4"]
```

```powershell
elfo build -t my-desktop .
```

```powershell
elfo run --gui my-desktop
```

- `ENV XDG_SESSION_TYPE=x11` 告诉 Elfo 这个镜像是一个桌面：各 toolkit 会指向 X11（`GDK_BACKEND=x11`、`QT_QPA_PLATFORM=xcb`），且不设置 `WAYLAND_DISPLAY`，这样不会有程序在桌面之外打开窗口。
- Alt+F4 等按键交给桌面处理。用 Alt+Tab 或 Windows 任务栏切换到别处；在任务栏中关闭 "Elfo" 窗口会结束会话。
- 屏幕以主显示器的大小启动，并跟随其分辨率变化；`xrandr` 可列出常见尺寸、切换到其中之一，也接受新的模式。没有系统 D-Bus，因此依赖它的功能（例如电源管理）不可用。

## 显卡

使用 `--gpus all`(Compose 中为 `gpus` 或设备预留)、`--device /dev/dri`、`-v /dev/dri:/dev/dri` 或 `--privileged` 时，容器使用 Windows 的显卡。除显卡自身的驱动外，Windows 上无需安装任何东西。

```powershell
elfo run --gui --gpus all my-image vkcube
```

- Vulkan：Elfo 在容器中加入一个驱动(`/usr/share/vulkan/icd.d/elfo.json`)，把每个调用交给 Windows 的 Vulkan。镜像需要 Vulkan 加载器(Alpine 上为 `vulkan-loader`，Debian 上为 `libvulkan1`)。使用 `--gui` 时，程序可呈现到 Wayland 和 X11 窗口。
- OpenGL 与 OpenGL ES：由 Mesa 经 Vulkan(Zink)绘制。当镜像带有 Vulkan 加载器且 `GALLIUM_DRIVER`、`MESA_LOADER_DRIVER_OVERRIDE`、`LIBGL_ALWAYS_SOFTWARE` 均未设置时，Elfo 设置 `GALLIUM_DRIVER=zink`。Mesa 的安装方式与不使用显卡时相同。
- 每个完成的帧都要复制回内存再交给合成器，因此很大的窗口比在 Linux 上开销更高。
- 使用 NVIDIA 显卡时，与 Docker 加 NVIDIA container toolkit 一样提供 CUDA、NVML 和 `nvidia-smi`。在带 glibc 的镜像(Debian、Ubuntu)中，且 Windows 装有 WSL 时，容器得到与 WSL2 上的 Docker 相同的内容：`/dev/dxg`(Elfo 把其调用交给 Windows 的图形内核)，以及 NVIDIA 与 Microsoft 的 Linux 库(`libcuda`、`libnvidia-ml`、`libdxcore`、`nvidia-smi`)，这些库在容器启动时从本机读取，从不复制。使用驱动 API、NVIDIA 运行时库(`libcudart`)或 PyTorch 的程序都能在显卡上运行。与 WSL2 一样，没有 `/dev/dri` 或 `/dev/nvidia*` 节点。
- 在不带 glibc 的镜像(Alpine)中，或 Windows 未装 WSL 时，Elfo 的 `libcuda.so.1` 和 `libnvidia-ml.so.1` 把每个调用交给 Windows 的 `nvcuda.dll` 和 `nvml.dll`，`nvidia-smi` 运行 Windows 的那一个。这种方式只支持驱动 API 和 NVML：`libcudart` 会对驱动做完整性校验，转发库无法通过(`Error 103: integrity checks failed`)。不列出任何 Windows 进程，改变显卡设置的选项以 `Insufficient Permissions` 被拒绝。
- 使用过显卡的进程经 `fork` 产生的子进程没有显卡：在 CUDA 中得到 `CUDA_ERROR_NOT_INITIALIZED`，与 Linux 相同。该子进程随后执行的程序可经 `/dev/dxg` 使用 CUDA，但没有 Vulkan：它用处理器绘制 OpenGL，看不到 Vulkan 显卡(例如启动所运行游戏的编辑器)，经转发库也用不了 CUDA。Windows 的图形驱动留在 `fork` 出的进程内存中，却没有了它的线程和连接，无法在那里重新启动。
- 已在 NVIDIA RTX 3090 上测试(`nvidia-smi`、`libcudart` 11 和 12、Debian 上的 PyTorch 2.15 训练、CUDA 内核与回调，Alpine 的 `vulkaninfo`、Wayland、XCB 和 Xlib 上的 `vkcube`、`glxgears` 和 `es2gears`)。

## 声音

Linux 程序的声音通过 Windows 播放。Elfo 在容器内自带 PulseAudio 服务器：主机上无需安装任何东西，`PULSE_SERVER` 已经设置好。

| 容器的运行方式 | 播放 | 麦克风 |
|---|---|---|
| `run --gui` | 是 | 否 |
| `run --device /dev/snd`, `run --privileged` | 是 | 是 |
| `-v /run/user/1000/pulse:/run/user/1000/pulse`（或直接挂载 socket），与 Linux 主机上一样 | 是 | 是 |
| 其他情况 | 否 | 否 |

```powershell
elfo run --device /dev/snd my-image paplay /sounds/bell.wav
```

- 程序的每个音频流对应 Windows 默认设备上的一个流，因此受 Windows 音量合成器控制，并跟随默认设备的切换。`pactl` 可以列出和修改音频流、音量和静音。
- 支持从 8 位到 32 位浮点、A-law 和 μ-law 的采样格式，任意采样率，最多 32 声道；重采样和声道混合由 Windows 完成。
- 使用 PulseAudio 的程序只需要客户端库（`libpulse`）。只支持 ALSA 的程序在 `--device /dev/snd`（或 `--privileged`）下即可运行，镜像中无需插件：容器拥有一块名为 `Elfo` 的声卡的内核设备 `controlC0`、`pcmC0D0p` 和 `pcmC0D0c`，支持 `mmap` 或读写传输以及 `poll`，并在 `/sys/class/sound` 中有对应条目（特权容器还有 `/proc/asound`，其他情况下 Docker 会隐藏它）。它通过 Windows 默认设备播放和录音；它的混音器（`amixer`、`alsamixer`）就是这些设备的音量和静音，修改它会同时修改 Windows 中的设置。与没有硬件混音的声卡一样，每个 `hw` 设备同一时间只能由一个程序占用（无论它在本容器还是在另一个获得该声卡的容器中）（其他程序会收到 `Resource busy`），而 `default` 设备经由 `dmix` 和 `dsnoop` 共享它（包括 `/dev/snd/timer`）。同样与 Linux 一致：状态页和控制页可以映射，两个方向可以链接，描述符可以传给其他进程，设备节点为 `root:audio`（gid 29）、权限 0660。MIDI 同样可用：音序器（`/dev/snd/seq`，因此 `aplaymidi`、`aconnect`、`aseqdump` 和软件合成器彼此可见，跨容器也是如此，就像在同一台 Linux 主机上）有一个 `Midi Through` 端口，并为声卡 0 提供与每个 Windows MIDI 设备对应的端口；`/dev/snd/midiC0D0`（`amidi`）以原始 MIDI 方式提供它们。与 USB 声卡一样，没有 `hwdep` 设备。
- 服务器运行在沙箱内，从中传出的只有数字和采样。声音需要沙箱。未获得麦克风的容器无法使用麦克风，没有 `--gui` 的容器无法打开窗口或使用剪贴板。
- 可用 `pactl load-module` 加载和卸载模块：`module-null-sink`、`module-loopback`、`module-remap-sink`、`module-virtual-sink`、`module-combine-sink`、`module-null-source`、`module-remap-source`、`module-virtual-source`、`module-pipe-sink`、`module-pipe-source`、`module-native-protocol-unix` 和 `module-native-protocol-tcp`。每个输出都有一个监视源。当容器可以录音时，Windows 输出的监视源录下 Windows 播放的全部声音，否则只录下容器自身的声音。
- 采样缓存（`pactl upload-sample` 和 `play-sample`）以及客户端与服务器之间的共享内存（POSIX 和 memfd）均可使用。`module-echo-cancel`（用自适应滤波器从麦克风中去掉输出播放的声音）、`module-ladspa-sink`（插件是镜像中的 Linux 代码，作为容器中的程序用其 C 库运行，musl 或 glibc）、`module-equalizer-sink`（与 PulseAudio 一样，在 `load-module module-dbus-protocol` 之后通过 D-Bus 调节；`qpaeq` 通过已设置好的 `PULSE_DBUS_SERVER` 找到它；使用声音的程序一旦有会话总线，也可通过总线上的 `org.PulseAudio.ServerLookup1` 找到）、`module-simple-protocol-tcp` 和 `-unix`、`parec --monitor-stream` 以及向流发送的“已移动”通知同样可用。

## 日志驱动

`--log-driver`/`--log-opt` 和 Compose 的 `logging` 支持 Docker 的驱动，选项和错误信息相同：

| 驱动 | 日志去向 |
| --- | --- |
| `json-file`（默认）、`local` | `containers\<name>\log`，按 `max-size` 和 `max-file` 轮转 |
| `none` | 不保存；`logs` 被拒绝 |
| `syslog` | `udp://`、`tcp://` 或 `tcp+tls://`（`syslog-tls-ca-cert`、`-cert`、`-key`、`-skip-verify`），RFC 3164 或 5424；`unix://` 和 `unixgram://` 连接容器在共享目录或卷中绑定的套接字，以本机路径指定（`unix:///C:/data/log.sock`） |
| `gelf` | `udp://`（压缩、分块）或 `tcp://` |
| `fluentd` | `tcp://` 或 `tls://`，或 `unix://`（同 syslog），支持异步模式、确认和重试 |
| `splunk` | HTTP Event Collector，`inline`、`json` 或 `raw` 格式 |
| `awslogs` | CloudWatch Logs；凭据来自 `AWS_*` 变量、`~/.aws/credentials`、容器端点或 EC2 实例角色（同时提供区域） |
| `journald`、`gcplogs`、`etwlogs` | 与没有 journal、Google 凭据或该插件的 Linux 主机上的 Docker 报相同错误 |

把日志发往别处的驱动同时保留一份本地副本供 `logs` 读取（dual logging）：`cache-max-size`（20m）、`cache-max-file`（5）和 `cache-disabled`。`tag`、`labels`、`labels-regex`、`env`、`env-regex`、`mode=non-blocking` 和 `max-buffer-size` 与 Docker 一致。驱动连不上服务器时容器不会启动。TLS 信任 Windows 的证书颁发机构。

## Compose 全局选项

- `--ansi always|never|auto` 和 `--no-ansi` 控制 `up` 与 `logs` 中服务前缀的颜色(每个服务一种颜色,与 Compose 一致)。
- `--compatibility` 将容器命名为 `<项目>_<服务>_<n>`,与 Compose v1 相同。
- `--all-resources` 还会创建并列出没有服务使用的网络和卷。
- 互不依赖的服务会同时启动和停止。`--parallel N`（或 `COMPOSE_PARALLEL_LIMIT`）限制同时拉取的镜像数量以及同时启动或停止的容器数量；默认不限制。
- `config --no-interpolate` 保持 `${VAR}` 原样;`--no-normalize` 输出合并后但未规范化的文件;`--no-path-resolution` 保留相对路径;`--no-consistency` 跳过对未定义服务、网络和卷的检查;`--resolve-image-digests` 和 `--lock-image-digests` 将每个镜像固定到拉取时记录的 digest(本地构建的镜像会失败,与 Docker 中没有注册表的镜像一样)。

## 其他版本的容器

升级之后，由旧版 Elfo 启动的容器继续以旧版运行，新的命令行可以操作它们。`stop`、`kill`、`rm`、`restart`、`pause`、`unpause`、`exec`、`cp`、`diff`、`logs`、`inspect`、`port`、`ps`、`compose ps`、`compose stop` 和 `compose down` 与其他容器相同。

需要另一版本保存在内存中的结构的操作会被拒绝，消息以 `another version of Elfo started it, restart it with this one` 结尾：`--pid container:x`、`--ipc container:x`、`--network container:x`、该容器挂载的 `tmpfs` 卷，以及对 0.2.4 或更早版本容器的 `top`。`stats` 在 `PIDS` 列显示 `--` 并给出相同的消息，API 的 `pids_stats` 为空。`--pid host` 和 `--ipc host` 启动时不包含另一版本的容器，并在 stderr 上列出它们一次。不同版本之间的 Unix 套接字（无论按路径还是按抽象名称）互不相通。`elfo restart` 会用新版本重新启动容器。

## Docker API

`elfo api` 提供 Docker Engine API（版本 1.47），让 `docker` CLI、`docker compose`、各种 SDK 和 IDE 可以直接使用 Elfo。

```powershell
elfo api
```

```powershell
docker -H npipe:////./pipe/elfo_engine ps
```

不带 `-H` 时监听命名管道 `npipe:////./pipe/elfo_engine`，只有你的 Windows 用户可以打开。`-H` 也接受 `tcp://127.0.0.1:2375` 和 `unix://<路径>`，可以重复使用。TCP 地址没有身份验证：能访问它的人就能控制 Elfo。`DOCKER_HOST` 可让整个终端中的客户端指向该服务器。

`docker build`、`docker buildx build` 和 `docker compose build` 按默认设置即可使用：该 API 提供 BuildKit 控制服务和客户端会话（构建上下文、命名上下文、secret、registry 凭据和 `-o` 输出）。`DOCKER_BUILDKIT=0` 仍然选择经典构建器。`docker buildx du`、`docker builder prune` 和 `docker buildx history`（`ls`、`inspect`、`logs`、`rm`）读取同一份缓存以及最近 50 次构建（`ELFO_HOME\buildhistory`）。

通过 API 执行 `attach` 与命令行相同：接管（hijack）的流（没有终端时标准错误单独传送）和 websocket（`/containers/{id}/attach/ws`）都支持输入、`detachKeys` 以及任意数量的同时连接的客户端。与 Docker 相同，通过 API 时，客户端的输入结束也会结束发给它的输出，除非容器有终端，或容器的输入随该客户端结束（`StdinOnce`）。

终端窗口大小随客户端变化（容器与 exec 的 `resize`），程序会收到 `SIGWINCH`。

容器可以通过 `-v /var/run/docker.sock:/var/run/docker.sock`、`--use-api-socket` 或 Compose 的 `use_api_socket` 获得该 socket；此时 Elfo 会为它提供 API，无需运行 `elfo api`。和 Docker 一样，这样的容器可以控制镜像、容器和卷，并能挂载你的用户可读的任何文件夹。

## 相关命令

`ps`、`inspect`、`top`、`stats`、`port`、`events`、`volume`、`network`、`system`、`version`、`info`、`images`、`tag`、`rmi`、`save`、`import`、`history`、`commit`、`login`、`logout`、`push`、`search`、`prune`、`image prune`、`builder prune` 和 `create` 均已实现。`--format` 接受 Go 模板的一个子集（字段路径、`json`、`index`、`join`、`len`、`lower`、`upper`、`title`、`split`、比较、`if`、`range`、`with` 以及 `table` 前缀）。

`elfo version` 和 `elfo info` 将平台报告为 `linux/amd64`，存储驱动为 `elfo-ram`，隔离为 `appcontainer`。
