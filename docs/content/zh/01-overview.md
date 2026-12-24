---
title: 概览
section: 入门
---

# 概览

Elfo 是一个用 Rust 编写的加载器，可以在 Windows 上直接运行未经修改的 Linux x86-64 ELF 二进制文件。它不需要虚拟机，不需要 Linux 内核，也不需要 WSL。二进制文件被映射到加载器自己的进程中，其 `syscall` 指令会被拦截，每次调用都被翻译为一个 Windows 操作。

在加载器之上，Elfo 把程序作为轻量级容器运行，并模仿 Docker CLI 和 Docker Compose。你可以在普通的 Windows 主机上根据 Dockerfile 构建镜像、运行镜像、发布端口、挂载卷，并启动 Compose 项目。

## Elfo 是什么

- 一个 syscall 翻译器。guest 代码在 CPU 上原生运行，只有系统调用是被模拟的。
- 对 Windows 所缺能力的模拟器：`mmap`、`/proc`、`fork`、信号、Unix 权限、伪终端、SysV IPC、FIFO、inotify 等。
- 面向单台 Windows 机器的容器运行时。隔离使用 AppContainer 和 Job Object（参见[隔离](isolation.md)）。
- 一个仿照 Docker 的命令行工具：`elfo run`、`elfo build`、`elfo ps`、`elfo compose up` 等。

## Elfo 不是什么

- 它不是 Linux 内核。没有内核 namespace、没有 cgroup，也没有真实设备：Elfo 模拟程序所看到的部分（capability、`/sys/fs/cgroup`、`/dev`）。少数没有对应机制的选项列在[兼容性](compatibility.md)中。
- 它不是 hypervisor。它只运行 x86-64 Linux 二进制文件，且只能在 x86-64 Windows 主机上运行。
- 它不转换程序。guest 就是原始的 ELF 文件。
- 它不是守护进程。命令都是加载器自己的子命令；当客户端需要时，由 `elfo api` 提供 Docker Engine API（见[容器](containers.md#docker-api)）。

详细的功能清单请参见[兼容性](compatibility.md)。

## 适用场景

如果你想在 Windows 上以很小的开销运行 Linux 用户态程序或容器镜像，并且不想安装虚拟机或 Linux 子系统，Elfo 就很合适。它也可以用作测试平台：guest 的文件可以放在 RAM 中，并且 guest 看到的是完全模拟的环境。

对于需要真正内核功能的程序，它并不合适：原始设备、内核 namespace、cgroup 计量、内核模块或特权网络。

## 主要功能

| 领域 | Elfo 提供的能力 |
| --- | --- |
| 执行 | 静态和动态 x86-64 ELF（musl 和 glibc）、PIE、`PT_INTERP` 解释器、`execve`、线程、`fork`/`vfork`/`clone` |
| 内存 | 模拟的 `mmap`（私有写时复制、带回写的共享映射）、基于 RAM 的文件 |
| 文件 | 默认使用真实磁盘，可选的 RAM 文件系统，虚拟的 `/proc`、`/dev`、`/etc/hosts`，Unix 权限 |
| 进程 | 进程树、信号、定时器、SysV IPC、futex、管道、FIFO、伪终端、`inotify`、`eventfd`、`timerfd` |
| 网络 | Winsock 套接字、guest 可见端口、来自子网的地址（IPv4 和 IPv6）、内置 DNS、封闭网络 |
| 容器 | 注册表、日志、事件、重启策略、健康检查、`exec`、`cp`、`diff`、`commit` |
| 镜像 | Dockerfile 构建、rootfs 构建、OCI 和 `docker save` 镜像、pull 和 push |
| Compose | 项目、网络、卷、profile、`depends_on`、`develop.watch` |
| 隔离 | AppContainer、Job Object 限制、通过 Windows 权限访问卷 |

## 与 WSL2 和 Docker Desktop 的比较

| | Elfo | WSL2 | Docker Desktop |
| --- | --- | --- | --- |
| Linux 内核 | 无（翻译 syscall） | 轻量级虚拟机中的真实内核 | 虚拟机中的真实内核 |
| 内存开销 | 仅加载器进程 | 带有独立内存的虚拟机 | 带有独立内存的虚拟机 |
| 内核功能（namespace、cgroup、设备） | 否 | 是 | 是 |
| 资源限制 | 通过 Job Object 限制 CPU 和进程数；整个容器的内存由加载器的 OOM killer 限制；ulimits、`/dev/shm` 大小和 I/O 速率由加载器限制 | cgroup | cgroup |
| 隔离 | AppContainer 和 Job Object | 虚拟机边界 | 虚拟机边界 |
| Syscall 覆盖范围 | 部分：Elfo 已实现的部分 | 完整 | 完整 |
| Docker Engine API | 通过 `elfo api`，无需守护进程 | 本身不提供 | 是 |

坦率的取舍是：Elfo 启动很快，不需要虚拟机，但它只实现了 Linux 系统调用接口的一部分，并且隔离性弱于虚拟机边界。使用了 Elfo 未实现的 syscall 的程序会失败。

!!! note "状态"
    项目路线图已经关闭：所有计划的步骤都已完成。历史记录保存在 git 仓库中。Docker 功能的覆盖情况记录在[兼容性](compatibility.md)中。

## 后续步骤

- [安装](install.md) Elfo。
- 按照[快速入门](quickstart.md)操作。
- 阅读[工作原理](how-it-works.md)以了解其设计。
