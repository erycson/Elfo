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
| 内存 | 物理内存的一半 | `ELFO_LIMIT_MEMORY`（字节） |
| 进程数 | 256 | `ELFO_LIMIT_PROCESSES` |

`run <image>` 从 manifest 中设置它们（`mem_limit`、`pids_limit`、CPU 相关键和 `deploy.resources.limits`），`update` 可以在容器运行时修改。

!!! note "内存限制是针对每个进程的"
    `JOB_OBJECT_LIMIT_PROCESS_MEMORY` 限制的是每个进程，而不是整个 Job。包含许多进程的容器，总用量可能超过该限制。Elfo 没有整个 Job 范围的内存上限。

### 文件代理

镜像和 Compose manifest 通过继承的内存 section（`ELFO_PACKAGE`）传递给子进程。guest 的根文件系统保存在加载器的内存中，因此对它的写入会在容器结束时消失。持久化需要使用卷。

对于卷，子进程通过管道通道（`ELFO_CHANNEL`）发送请求。父进程检查路径是绝对路径、不包含 `..` 并且位于某个已声明的根目录之内，然后打开它，并通过 `DuplicateHandle` 返回句柄。对于链接，它还会检查目标仍位于某个根目录之内。不会修改主机上的任何 ACL。代理的根目录包括卷的主机文件夹、`containers\<name>\anon` 中的匿名卷，以及缓存日志的父文件夹。每个 guest 进程都有自己的通道；`fork` 之后会请求一个新的通道。

## 资源限制及其执行者

| 设置 | 效果 |
| --- | --- |
| `mem_limit`、`deploy.resources.limits.memory`、`-m` | Job 限制，按进程。`memswap_limit` 会提高它（Windows 将 RAM 和 swap 一起提交）；`-1` 取消限制 |
| `pids_limit`、`deploy.resources.limits.pids`、`--pids-limit` | Job 的活动进程数限制 |
| `cpus`、`cpu_quota`/`cpu_period`、`cpu_percent`、`deploy.resources.limits.cpus` | Job 的 CPU 硬上限 |
| `cpu_shares` | Job 的 CPU 权重 |
| `cpuset`、`cpu_count` | Job 的 CPU 亲和性 |
| `ulimits`、`shm_size`、`blkio_config` 速率 | 由加载器执行：打开文件数、文件大小、进程数、`/dev/shm` 大小、I/O 速率 |
| `blkio_config` 权重、`mem_swappiness`、`mem_reservation`、`oom_*`、`cpu_rt_*`、`cpuset_mems` | 像 Docker 一样校验，guest 可见；Windows 不做强制 |
| `privileged`、`cap_add`、`cap_drop`、`security_opt`、`group_add`、`sysctls` | 由加载器模拟（见[容器](containers.md)）；绝不会放宽 AppContainer |
| `pid: host`、与主机或其他容器共享 IPC | 警告，无效果 |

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
- 内存限制是针对每个进程的。由加载器执行的限制（ulimits、I/O 速率）位于 guest 自己的进程中，因此无法阻挡恶意代码。
- 不要把 Elfo 当作像虚拟机那样用来隔离恶意代码的沙盒。把它用于你原本会在普通容器中运行的代码，并且对 `run` 保持 `ELFO_SANDBOX` 为默认值。
- `exec` 仅适用于正在运行的容器。`cp`、`diff`、`export` 和 `commit` 也适用于已停止的容器:可写层保存在容器记录中,`start` 会把它还原。
