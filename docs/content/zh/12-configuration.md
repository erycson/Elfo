---
title: 配置
section: 参考
---

# 配置

## 环境变量

### 可以设置的变量

| 变量 | 含义 | 默认值 |
| --- | --- | --- |
| `ELFO_HOME` | 存放镜像、卷、容器、事件和凭据的文件夹 | `%USERPROFILE%\.elfo` |
| `ELFO_ROOT` | 独立模式下的 guest 根目录 | 程序所在的文件夹 |
| `ELFO_TMPFS` | 以逗号分隔的、保留在 RAM 中的 guest 路径前缀。`/` 表示全部。 | 未设置：全部在磁盘上 |
| `ELFO_GROWS` | RAM 文件段大小：`kb:N`、`mb:N` 或 `gb:N`，向上取整到 64 KB | `mb:2` |
| `ELFO_SANDBOX` | `0` 不隔离，`1` 仅 Job Object，其他情况下 `run <image>` 使用 AppContainer 加 Job | 未设置 |
| `ELFO_LIMIT_MEMORY` | 容器的内存限制，单位为字节（见[隔离](isolation.md)） | 物理内存的一半（按进程） |
| `ELFO_LIMIT_PROCESSES` | Job Object 的最大活动进程数 | 256 |
| `ELFO_NO_TRAMP` | 如果设置（任意值），禁用 `syscall` 和 `fs:` 访问的跳转 stub | 未设置 |
| `ELFO_NO_FSGSBASE` | 如果设置（任意值），模拟 `fs:` 访问，而不使用 FS 寄存器 | 未设置 |
| `ELFO_HUB` | `search` 的基础 URL | `https://hub.docker.com` |
| `ELFO_CACHE_FRONTEND` | 带 `--cache-from`/`--cache-to` 的构建所用的 Dockerfile 前端；`off` 保留 Elfo 的构建器和缓存格式 | `docker/dockerfile:1.29.0` |
| `LOADER_TRACE` | 如果设置，向 stderr 打印 `[trace]` 行；`calls` 只打印每个系统调用的次数和耗时 | 未设置 |
| `ELFO_DUMP` | 退出时把 RAM 文件系统作为层 tar 写入给定文件。由 Dockerfile `RUN` 使用。 | 未设置 |
| `ELFO_KEEP_TEMP` | 如果设置（任意值），启动时不处理旧版本遗留在 `%TEMP%` 中的层文件 | 未设置 |
| `ELFO_API_TRACE` | 设置后，`elfo api` 把每个 BuildKit 请求打印到 stderr | 未设置 |
| `ELFO_GUI_TRACE` | 设置后，`--gui` 的 X11 服务器把它返回的 X 错误打印到 stderr | 未设置 |

对于 `run <image>`，manifest（`mem_limit`、`pids_limit`、`deploy.resources.limits`）会设置这两个限制变量。参见[隔离](isolation.md)。

### Compose 变量

`COMPOSE_FILE`、`COMPOSE_PATH_SEPARATOR`、`COMPOSE_ENV_FILES`、`COMPOSE_DISABLE_ENV_FILE`、`COMPOSE_PROFILES`、`COMPOSE_PROJECT_NAME` 和 `COMPOSE_PARALLEL_LIMIT`。参见 [Compose](compose.md)。

### 内部变量

加载器会为其自己的子进程设置这些变量。请不要手动设置。

| 变量 | 用途 |
| --- | --- |
| `ELFO_SANDBOX_CHILD` | 标记沙盒子进程 |
| `ELFO_CHANNEL` | 代理的管道句柄（请求、回复、文件夹） |
| `ELFO_PACKAGE` | 承载镜像和 manifest 的内存 section 的句柄 |
| `ELFO_NETWORK` | 网络类型：`bridge`、`none`、`internal`、`host` |
| `ELFO_CTL` | 容器的控制文件夹 |
| `ELFO_ID` | 正在运行的容器在注册表中的 id |
| `ELFO_NAME` | 容器名称（同时也是匿名卷的键） |
| `ELFO_SERVICE`、`ELFO_PROJECT` | Compose 服务和项目 |
| `ELFO_SUPERVISED` | 标记在重启 supervisor 之下的运行 |
| `ELFO_TEE_LOG` | 使前台运行把其输出复制到容器日志 |
| `ELFO_ATTACH` | 从第一个字节起就跟踪其输出的容器所用的管道、需等待的客户端数量和窗口大小 |
| `ELFO_LIMIT_CPU_RATE`、`ELFO_LIMIT_CPU_WEIGHT`、`ELFO_LIMIT_CPUSET`、`ELFO_CGROUP` | 来自 manifest 的 CPU 和内存限制 |
| `ELFO_OOM_WAKE` | 唤醒 OOM killer 的事件句柄 |
| `ELFO_TEE_ROTATE`、`ELFO_TEE_QUIET` | 日志轮转；输出只写入日志（分离运行的容器） |
| `ELFO_PIDSLOT`、`ELFO_PIDNS`、`ELFO_IPCNS` | 进程编号以及共享的 PID 和 IPC namespace |
| `ELFO_HOSTNAME`、`ELFO_PORTS` | 默认主机名；第一个进程选定的端口 |
| `ELFO_TTY` | 容器带有模拟终端（`-t`） |

所有 `ELFO_*` 变量和 `LOADER_TRACE` 都会从 guest 的环境中移除。

## ELFO_HOME 布局

文件和文件夹的表格请参见[存储](storage.md)。

## 退出码

| 代码 | 含义 |
| --- | --- |
| 0 到 255 | guest 的退出状态（`exit & 0xff`） |
| 128 + n | guest 因信号 `n` 而终止 |
| 137 | 进程在未报告的情况下消失或加载器被从外部结束的容器，被健康检查 supervisor 杀死的容器，或被 OOM killer 杀死的进程（128 + 9） |
| 125 | `run` 被拒绝或容器无法启动，或 `create` 收到不合理的选项 |
| 126、127 | `run`：程序不允许执行，或找不到程序 |
| 1 | 加载器错误。消息会以 `[loader] <message>` 的形式打印到 stderr。Docker 也有的消息按 Docker 的写法打印：`Error response from daemon: <message>`；如果是 Docker 客户端的消息，则只打印消息本身。 |
| 2 | 用法错误 |

## 命令概览

| 形式 | 含义 |
| --- | --- |
| `loader <program> [args...]` | 运行 Linux ELF 文件 |
| `elfo build ...` | 构建镜像 |
| `elfo run ...` | 运行镜像 |
| `elfo api` | 提供 Docker Engine API |
| `elfo compose ...` | Compose 命令 |
| `loader <docker command> ...` | `exec`、`attach`、`diff`、`export`、`cp`、`create`、`start`、`stop`、`restart`、`kill`、`rm`、`ps`、`inspect`、`logs`、`wait`、`pause`、`unpause`、`top`、`stats`、`port`、`rename`、`update`、`events`、`volume`、`network`、`system`、`version`、`info`、`prune`、`images`、`tag`、`rmi`、`save`、`load`、`pull`、`import`、`history`、`commit`、`login`、`logout`、`push`、`search` |

别名：`image ls` 和 `image list` 是 `images`，`image rm` 是 `rmi`，还有 `image inspect`、`image prune`、`container ls`（`ps`）、`container rm`（`rm`）、`buildx build` 和 `builder build`（`build`），以及 `builder prune`。
