---
title: 隔离
section: 概念
---

# 隔离

`elfo run <image>` 可以在 Windows AppContainer 和 Job Object 中运行 guest。本页解释各个层次、这些限制实际上做了什么，以及边界薄弱的地方。

## 分层

| 层 | 用途 |
| --- | --- |
| AppContainer | 低权限的 Windows 令牌。guest 无法打开未授予该 AppContainer 的文件、管道或网络端点。 |
| Job Object | 限制内存和进程数，并在 Job 关闭时终止所有进程。 |
| 卷权限 | 每个卷文件夹只授权给挂载它的容器所持有的 capability。权限无法覆盖的情况由父进程中的代理处理。 |

### AppContainer

容器运行在**低特权 AppContainer**（LPAC）中：连 Windows 向所有应用包开放的内容（授予 `ALL APPLICATION PACKAGES` 的文件、注册表项和对象）它也拿不到，只能访问它自己的 capability 指明的内容。它还持有 `registryRead`，Windows 要求有它才能在 LPAC 中打开套接字。

`--isolation compat`（Compose：`isolation: compat`）让容器改在普通 AppContainer 中运行，用于更严格的模式造成妨碍的情况。`--network none` 的容器总是如此：没有网络 capability 的 LPAC 中，Windows 不允许打开任何套接字，连回环也不行。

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
    显式设置的限制（`-m`、`mem_limit`、`update`、`ELFO_LIMIT_MEMORY`）是覆盖容器所有进程的 cgroup。Windows 内核用硬性工作集上限把它们的物理内存压在限制之内，因此永远不会超出；放不下的部分换出到页面文件，最多为 `--memory-swap` 给出的 swap（未指定时与限制相同，`-1` 表示不设上限）。超过内存加 swap 后，OOM killer 杀死 badness 最高的进程（与 Linux 的算法相同：该进程触碰过的内存，无论驻留还是已换出，包括共享内存，加上页表，再按 `oom_score_adj` 调整），该进程以 137 退出，置位 `OOMKilled` 并发出 `oom` 事件；使用 `--oom-kill-disable` 时则挂起它，直到 `update` 给出更多内存。程序映射但没有触碰的内存（线程栈、分配器的 arena）与 Linux 一样不计入：Job 的按进程提交上限从不低于默认的一半物理内存。容器写入自己根文件系统的文件即使被映射也不计入：它们相当于磁盘上的文件，Linux 会丢弃其页面，而不会为此杀死进程。`tmpfs` 或 `/dev/shm` 中的内容则与 Linux 一样计入。没有显式限制时，只有它生效。

### 卷与文件代理

镜像和 Compose manifest 通过继承的内存 section（`ELFO_PACKAGE`）传递给子进程。guest 的根文件系统保存在加载器的内存中，容器在其中所做的更改会作为可写层保存到它的记录中，因此 `stop` 和 `start` 之后仍然保留（见[容器](containers.md)）。要在 `rm` 之后保留数据或共享数据，请使用卷。

guest 自己打开其卷中的文件，速度与原生 Windows 程序相同。为此，在容器启动之前，Elfo 在每个卷文件夹的权限中添加一个可继承条目，授予由该文件夹派生的 AppContainer capability（`rw` 和 `ro` 各不相同），并且只把容器所挂载卷的 capability 放入其令牌。因此一个容器无法访问另一个容器的卷，`:ro` 卷对 Windows 来说也是只读的。这些条目保留在文件夹上，不会放行其他任何对象，可用 `icacls <文件夹> /remove:g *<SID>` 删除。首次挂载大文件夹耗时较长，因为 Windows 要把条目传递给其中的所有内容（每 10 万个文件约 5 秒，仅一次）。

**移动**到卷中的文件或文件夹会保留原来的权限。当 Windows 拒绝 guest 时，请求通过管道通道（`ELFO_CHANNEL`）发送给父进程中的代理：它检查路径是绝对路径、不包含 `..` 并且位于已声明的卷之内，补上缺少的条目（绝不通过指向卷外的链接），然后应答。下一次访问即为直接访问。对于无法添加条目的整个卷，也由代理提供服务：没有权限机制的文件系统（FAT、exFAT、某些网络共享）、当前用户无权更改权限的文件夹，以及整个驱动器（保持原样）。每个 guest 进程都有自己的通道；`fork` 之后会请求一个新的通道。在默认的（低特权）AppContainer 中，Windows 还会拒绝读写链接以及在文件中打洞的控制请求；由代理替容器完成，因此卷中的一个链接要多发一条消息给它。

## 资源限制及其执行者

| 设置 | 效果 |
| --- | --- |
| `mem_limit`、`deploy.resources.limits.memory`、`-m`、`memswap_limit` | 整个容器的内存 cgroup：硬性物理限制，swap 最多为 `memswap_limit` 减去限制，之后由 OOM killer 处理 |
| `pids_limit`、`deploy.resources.limits.pids`、`--pids-limit` | 任务（进程和线程），同 Linux 的 pids cgroup：`fork` 和 `pthread_create` 返回 `EAGAIN`（`/sys/fs/cgroup/pids.*`）。Job 同时限制活动进程数 |
| `cpus`、`cpu_quota`/`cpu_period`、`cpu_percent`、`deploy.resources.limits.cpus` | Job 的 CPU 硬上限。没有 `cpuset` 时，进程还会固定在一小组性能核心上（CPU Sets；`nproc` 仍显示其余处理器），让唤醒不必跨越整台机器 |
| `cpu_shares` | Job 的 CPU 权重 |
| `cpuset`、`cpu_count` | Job 的 CPU 亲和性。逻辑处理器 0 和 1 属于 Windows：容器从不在它们上运行（指定它们的亲和性会丢掉这两个），也不把它们计算在内：`nproc`、`/proc/cpuinfo`、`/proc/stat`、`/sys/devices/system/cpu/online` 和 `cpuset.cpus.effective` 给出容器真正可以运行的处理器及其真实编号，与 Docker 使用 cpuset 时一样。少于四个处理器的机器保留全部 |
| `ulimits`、`shm_size`、`blkio_config` 速率 | 由加载器执行：打开文件数、文件大小、进程数、`/dev/shm` 大小、I/O 速率 |
| `mem_reservation`、`mem_swappiness` | 预留值是工作集的硬性下限；swappiness 设置页面的内存优先级 |
| `blkio_config` 权重与按设备权重、`--blkio-weight`、`--blkio-weight-device` | 同时做磁盘 I/O 的容器按权重比例分享磁盘（未设置时为 100），由加载器调度。容器只看到一块磁盘，因此该磁盘的按设备条目会取代权重 |
| `cpuset_mems` | 匿名内存分配在这些 NUMA 节点上；机器没有的节点会被拒绝 |
| `cpu_rt_*` | 丢弃并给出警告，与 Docker 在 cgroup v2 主机上一致 |
| `oom_kill_disable`、`oom_score_adj` | `oom_kill_disable` 改为挂起而不是杀死；`oom_score_adj` 在 `/proc` 中可见，并影响选择杀死哪个进程（-1000 永远不会被选中） |
| `privileged`、`cap_add`、`cap_drop`、`security_opt`、`group_add`、`sysctls` | 由加载器模拟（见[容器](containers.md)）；绝不会放宽 AppContainer |
| `pid`、`ipc` | `pid: host` 和 `container:x` 共享 PID namespace（`/proc`、信号）。使用 `container:x` 时，孤儿进程归 `x` 的第一个进程，由它等待；它结束时其他进程也随之结束；`ipc: shareable`、`host` 和 `container:x` 共享 SysV IPC、POSIX 队列和 `/dev/shm` |

## ELFO_SANDBOX 模式

| 值 | 行为 |
| --- | --- |
| 未设置（或不是 `0` 和 `1` 的任何值） | 对 `run <image>`：AppContainer 加 Job Object。独立运行的 `loader <program>` 不在沙盒中。 |
| `1` | 仅 Job Object，不使用 AppContainer。对于独立程序，加载器会在 Job 内把自己作为子进程重新启动。 |
| `0` | 完全不隔离。用于调试。 |

子进程会带有内部变量 `ELFO_SANDBOX_CHILD=1` 标记。

Dockerfile 的 `RUN` 步骤使用 `ELFO_SANDBOX=0` 运行 `elfo run`。Docker 构建以 root 身份运行，并且构建过程需要写入其文件系统。

## 安全边界

请务必实事求是地看待它能保护什么。

- AppContainer、卷权限和代理限制了 guest 能够访问主机上的哪些内容：卷之外的文件，以及按容器网络划分的网络访问。
- guest 和加载器共享同一个 Windows 进程。guest 可以运行任意原生代码，因此 guest 的受限程度仅取决于其外围的 AppContainer 令牌。这里没有虚拟机边界。重写每个 `syscall` 是为了让 Linux 程序能够运行，并不是一道屏障：恶意的 guest 可以在自己的内存中找到 Windows 的函数并调用它们。
- Windows 内核漏洞或 AppContainer 本身的弱点超出了 Elfo 的控制范围。
- 物理内存由 Windows 内核限制；内存加 swap 的总量由加载器测量，因此在 OOM killer 介入之前，总量可能短暂超出上限。内存用量变化时，它每 1 到 4 ms 查看一次；没有任何变化时，间隔最长放宽到 40 ms。进程在退出、执行 `execve`、释放大段内存或有大量数据写入其内存之后，也会唤醒它并等待它处理。当 Windows 自身拒绝提供程序已映射的内存时，OOM killer 会先腾出空间，然后重新申请该页：它会结束已达到单进程提交上限的进程；若整机内存耗尽，则结束 badness 最高的进程。`memory.current`、`memory.peak` 和 `memory.swap.current` 对程序触碰过的每一页计一次，无论是否驻留；swap 不受限（`--memory-swap -1`）时以及进程被信号结束时也是如此。加载器只计入它在每个进程中的数据（小容器中为 2 到 7 MB），如同 Linux 计入内核为进程保存的内容；它的代码和 Windows 的库在内存中只有一份，由所有容器共用，不计入。有三种情况因 Windows 不提供信息而未计入。只存放过零的共享匿名内存页，在被移出内存时会被 Windows 丢弃，因此在再次触碰之前不计入（每页 4 KB；用零填满远大于限制的共享内存的程序，看起来只比限制多用一点）。进程在两次查看之间触碰又归还的内存，如果每块小于 1 MB，可能不计入峰值，每块差额不到 1 MB。其他进程写入 `tmpfs` 或 `/dev/shm` 文件的内容以 4 MB 为步长上报，因此每个写入进程可能使 swap 的数值滞后最多 4 MB。那里的稀疏文件每个写入位置按 32 KB 计（`ELFO_GROWS` 步长的 1/64），而 Linux 按 4 KB 计。在 guest 自己进程内执行的限制（ulimits、I/O 速率）无法阻挡恶意代码。
- 并非由 Elfo 设置的限制，例如外围 Windows Job（服务、构建代理、设有上限的终端）的限制，或整机内存不足，其作用与 Linux 上的父 cgroup 相同：以更严格的为准。`free`、`/proc/meminfo` 和 `memory.max` 显示容器自身的限制，而不是外围的限制，这也与 Linux 一致。Windows 拒绝提供的内存，可写的 `mmap` 无论多小仍会承诺，触碰时由 OOM killer 腾出空间，与 Linux 一致；对 `brk`（此时 `malloc` 改用 `mmap`）和代码表现为 `ENOMEM`，对新线程表现为 `EAGAIN`。线程栈只按实际触碰的部分占用该限制，而不是按其全部大小。有一种情况与 Linux 不同：当该限制剩余不足八分之一时，如果某个函数的栈帧约为 64 KB 或更大，编译时又没有栈探测（`-fstack-clash-protection`），而其线程此前从未用到这样的深度，程序可能以 `SIGSEGV` 结束，因为 Windows 没有地方报告这次缺页。
- 不要把 Elfo 当作像虚拟机那样用来隔离恶意代码的沙盒。把它用于你原本会在普通容器中运行的代码，并且对 `run` 保持 `ELFO_SANDBOX` 为默认值。
- `exec` 仅适用于正在运行的容器。`cp`、`diff`、`export` 和 `commit` 也适用于已停止的容器:可写层保存在容器记录中,`start` 会把它还原。
