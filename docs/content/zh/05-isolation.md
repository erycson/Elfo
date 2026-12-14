---
title: 隔离
section: 概念
---

# 隔离

`loader run <image>` 可以在 Windows AppContainer 和 Job Object 中运行 guest。本页解释各个层次、这些限制实际上做了什么，以及边界薄弱的地方。

## 分层

| 层 | 用途 |
| --- | --- |
| AppContainer | 低权限的 Windows 令牌。guest 无法打开未授予该 AppContainer 的文件、管道或网络端点。 |
| Job Object | 限制内存和进程数，并在 Job 关闭时终止所有进程。 |
| 文件代理（File broker） | 父进程代表 guest 打开主机路径，但仅限于已声明的卷根目录之内。 |

### AppContainer

配置文件名为 `elfo.guest`。网络访问取决于容器的网络：

| 网络 | AppContainer capability |
| --- | --- |
| `bridge`、默认、`host` | `internetClient`、`internetClientServer`、`privateNetworkClientServer` |
| `internal` | `privateNetworkClientServer` |
| `none` | 无 |

沙盒子进程从放置在 AppContainer 配置文件夹中的加载器可执行文件副本（`elfo-<size>-<mtime hex>.exe`）运行，因为 AppContainer 必须能够读取该可执行文件。每次运行还会获得一个独立的文件夹 `exec-<pid>\tmp`，用作子进程的 `TEMP`、`TMP` 和控制文件夹。

### Job Object

Job 使用以下限制：`JOB_OBJECT_LIMIT_PROCESS_MEMORY`、`JOB_OBJECT_LIMIT_ACTIVE_PROCESS`、`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`、`JOB_OBJECT_LIMIT_AFFINITY`（`cpuset`）以及 CPU 速率控制（`cpus`、`cpu_shares`）。

| 限制 | 默认值 | 覆盖方式 |
| --- | --- | --- |
| 内存 | 物理内存的一半（按进程）；显式设置的限制作用于整个容器 | `ELFO_LIMIT_MEMORY`（字节） |
| 进程数 | 256 | `ELFO_LIMIT_PROCESSES` |

`run <image>` 从 manifest 中设置它们（`mem_limit`、`pids_limit`、CPU 相关键和 `deploy.resources.limits`），`update` 可以在容器运行时修改。

!!! note "内存限制作用于整个容器"
    显式设置的限制（`-m`、`mem_limit`、`update`、`ELFO_LIMIT_MEMORY`）约束容器所有进程的物理内存总量：父进程监视它，并像 Linux 的 OOM killer 一样用 `SIGKILL` 杀死最大的进程（`--oom-kill-disable` 可关闭）。Job 本身的提交限制按进程计算，设为该值再加 1 GiB。没有显式限制时，只有 Job 的按进程限制生效。

### 文件代理

镜像和 Compose manifest 通过继承的内存 section（`ELFO_PACKAGE`）传递给子进程。guest 的根文件系统保存在加载器的内存中，容器在其中所做的更改会作为可写层保存到它的记录中，因此 `stop` 和 `start` 之后仍然保留（见[容器](containers.md)）。要在 `rm` 之后保留数据或共享数据，请使用卷。

对于卷，子进程通过管道通道（`ELFO_CHANNEL`）发送请求。父进程检查路径是绝对路径、不包含 `..` 并且位于某个已声明的根目录之内，然后打开它，并通过 `DuplicateHandle` 返回句柄。对于链接，它还会检查目标仍位于某个根目录之内。不会修改主机上的任何 ACL。代理的根目录包括卷的主机文件夹（包括位于 `ELFO_HOME\volumes` 下的匿名卷），以及缓存日志的父文件夹。每个 guest 进程都有自己的通道；`fork` 之后会请求一个新的通道。

## 资源限制及其执行者

| 设置 | 效果 |
| --- | --- |
| `mem_limit`、`deploy.resources.limits.memory`、`-m` | 整个容器的限制：超过时用 `SIGKILL` 杀死最大的进程。`memswap_limit` 用 RAM 加 swap 的总量替换它；`-1` 取消限制 |
| `pids_limit`、`deploy.resources.limits.pids`、`--pids-limit` | Job 的活动进程数限制 |
| `cpus`、`cpu_quota`/`cpu_period`、`cpu_percent`、`deploy.resources.limits.cpus` | Job 的 CPU 硬上限 |
| `cpu_shares` | Job 的 CPU 权重 |
| `cpuset`、`cpu_count` | Job 的 CPU 亲和性 |
| `ulimits`、`shm_size`、`blkio_config` 速率 | 由加载器执行：打开文件数、文件大小、进程数、`/dev/shm` 大小、I/O 速率 |
| `blkio_config` 权重、`mem_swappiness`、`mem_reservation`、`cpu_rt_*`、`cpuset_mems` | 像 Docker 一样校验，guest 可见；Windows 不做强制 |
| `oom_kill_disable`、`oom_score_adj` | `oom_kill_disable` 关闭 OOM killer；`oom_score_adj` 在 `/proc` 中可见，但不影响杀死哪个进程 |
| `privileged`、`cap_add`、`cap_drop`、`security_opt`、`group_add`、`sysctls` | 由加载器模拟（见[容器](containers.md)）；绝不会放宽 AppContainer |
| `pid`、`ipc` | `pid: host` 和 `container:x` 共享 PID namespace（`/proc`、信号）；`ipc: shareable`、`host` 和 `container:x` 共享 SysV IPC、POSIX 队列和 `/dev/shm` |

## ELFO_SANDBOX 模式

| 值 | 行为 |
| --- | --- |
| 未设置（或不是 `0` 和 `1` 的任何值） | 对 `run <image>`：AppContainer 加 Job Object。独立运行的 `loader <program>` 不在沙盒中。 |
| `1` | 仅 Job Object，不使用 AppContainer。对于独立程序，加载器会在 Job 内把自己作为子进程重新启动。 |
| `0` | 完全不隔离。用于调试。 |

子进程会带有内部变量 `ELFO_SANDBOX_CHILD=1` 标记。

Dockerfile 的 `RUN` 步骤使用 `ELFO_SANDBOX=0` 运行 `loader run`。Docker 构建以 root 身份运行，并且构建过程需要写入其文件系统。

## 安全边界

请务必实事求是地看待它能保护什么。

- AppContainer 和代理限制了 guest 能够访问主机上的哪些内容：卷之外的文件，以及按容器网络划分的网络访问。
- guest 和加载器共享同一个 Windows 进程。guest 可以运行任意原生代码，因此 guest 的受限程度仅取决于其外围的 AppContainer 令牌。这里没有虚拟机边界。
- Windows 内核漏洞或 AppContainer 本身的弱点超出了 Elfo 的控制范围。
- 内存限制由加载器执行（每 10 到 50 ms 检查一次物理内存），而不是由内核执行。在 guest 自己进程内执行的限制（ulimits、I/O 速率）无法阻挡恶意代码。
- 不要把 Elfo 当作像虚拟机那样用来隔离恶意代码的沙盒。把它用于你原本会在普通容器中运行的代码，并且对 `run` 保持 `ELFO_SANDBOX` 为默认值。
- `exec` 仅适用于正在运行的容器。`cp`、`diff`、`export` 和 `commit` 也适用于已停止的容器:可写层保存在容器记录中,`start` 会把它还原。
