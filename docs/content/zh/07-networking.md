---
title: 网络
section: 概念
---

# 网络

Elfo 不会创建虚拟网络适配器。guest 套接字就是真实的 Winsock 套接字。加载器负责翻译端口，并通过虚拟 loopback 地址在容器之间路由流量。

## 端口

guest 看到的是它自己的端口号，Elfo 会把它们映射到主机端口。

- 发布端口 `8080:80` 把主机端口 8080 映射到 guest 端口 80。guest 在 80 上监听，`getsockname`、`accept` 和 `recvfrom` 都报告 80。
- 未发布的端口会获得由系统选择的空闲端口。它只能由容器自身通过 guest 端口号访问。
- 使用 `network_mode: host` 时，guest 直接使用主机端口号。

guest 到真实端口的映射表保存在容器各进程共享的内存中。反向映射表由每个进程各自保存。

端口语法接受范围、前置的地址（`ip:host:guest`、`[::1]:host:guest`、`ip::guest`）以及协议后缀 `tcp`、`udp` 或 `sctp`。TCP 和 UDP 是两张独立的表，地址限定主机端口监听的位置（长格式中为 `host_ip`）。`sctp` 按 TCP 发布。长格式中的 `mode`、`name` 和 `app_protocol` 会被接受并忽略。`-P` 将镜像的 `EXPOSE` 端口和 `expose` 发布到主机的空闲端口。

对同一地址进行大量短连接之后，连接仍然可用，与 Linux 一致：Windows 按顺序分配本地端口，不会跳过仍处于 `TIME_WAIT` 的端口，并且大约 1.6 万个之后就会用尽。这种情况下，Elfo 会新建一个套接字，绑定到 Windows 端口范围以下的随机端口，然后重新连接。

在回环地址上，`connect` 会立即得到结果：连接无人监听的端口大约一毫秒就被拒绝（Windows 原本会在 2 秒内反复重发 SYN），非阻塞套接字在调用返回时就已经可写。

容器连接自身的 `127.0.0.1` 或 `::1` 的 TCP 连接实际经由 `AF_UNIX` 套接字传输，Windows 上它比 TCP 环回快数倍。程序看到的仍是 TCP：地址、选项、`poll` 事件和连接重置都一样。已发布的端口、其他容器以及本容器的其他地址仍照常使用 TCP。

## 网络模式

| 模式 | 行为 |
| --- | --- |
| 默认或 `bridge` | 通过 Winsock 的常规网络，带有下文所述的项目网络 |
| `host` | guest 端口就是主机端口 |
| `none` | 封闭：只有 loopback 和未指定地址可用；其他任何访问都会以 `ENETUNREACH` 失败 |
| `internal` 网络 | 相同的封闭行为，仅具有 `privateNetworkClientServer` capability |

当服务的所有网络都是 internal 时，该服务被视为 `internal`。服务引用了未声明的网络会报错。

## 项目网络与虚拟地址

Compose 项目的服务（以及共享同一用户网络的容器）通过形如 `127.77.0.n` 的地址互相访问。

- 在 Compose 项目中，`n` 是服务在文件中的位置，从 1 开始。一个项目最多可以有 250 个服务。
- 对于位于用户网络上的 `run` 容器，每个容器会获得一个 1 到 250 的索引，保存在其 spec 的 `index` 中。同一时间最多可以有 250 个容器处于网络中。

对 `127.77.0.n:port` 的连接会被路由到该服务所发布的真实主机端口。该映射位于一个名为 `Local\elfo-net-<hash of the project>`、包含 2048 个条目的共享 section 中。如果目标服务没有在监听，连接会指向端口 1 并被拒绝，这正是调用方所预期的。

## 名称解析

在容器中，Elfo 像 Docker 一样，用自己的 `/etc/hosts`、`/etc/hostname` 和 `/etc/resolv.conf` 覆盖镜像自带的文件。未设置 `hostname` 时，容器主机名是其短 id。

- `/etc/hosts` 为共享网络的服务（`network_mode: none` 除外）把以下名称映射到 `127.77.0.n`：服务名、其 `aliases` 以及 `container_name`。服务可以通过名称访问自己。`extra_hosts` 条目会被加入。
- 对于 `run` 容器，`hosts_of` 会计算共享网络上正在运行的对等方的容器名、12 个字符的 id 和网络别名。该列表被写入容器控制文件夹中的 `elfo-hosts-<pid>.txt`（`ip<TAB>name` 的行），并且控制线程会在容器运行期间刷新 `/etc/hosts`。
- `/etc/resolv.conf` 使用主机的 DNS 服务器（最多 3 个），除非设置了 `dns` 或 `dns_search`。

## Compose 示例

```yaml
services:
  db:
    image: db.tar
    networks: [back]
  web:
    image: web.tar
    ports: ["8080:80"]
    networks:
      back:
        aliases: [site]
networks:
  back: {}
```

这里 `web` 把 `db` 解析为一个 `127.77.0.n` 地址并连接到它；主机通过 8080 端口访问 `web`。

## Docker 网络命令

`network create`、`ls`、`inspect`、`rm`、`connect`、`disconnect` 和 `prune` 均已提供，并在 `ELFO_HOME\meta\networks` 下存储元数据。`--subnet` 和 `--gateway`（Compose 的 `ipam.config`）会被保存并由 `inspect` 显示。只有 `bridge` 驱动（也接受 `local`），其他驱动报错。

`network connect` 支持 `--ip`、`--link-local-ip`、`--link` 和 `--alias`；与 Docker 一样，`--ip` 需要用 `--subnet` 创建的网络。在 bridge 选项（`-o`、Compose 的 `driver_opts`）中，`enable_icc=false` 使容器之间无法互访，`enable_ip_masquerade=false` 禁止访问外部，`host_binding_ipv4` 指定未写地址的端口监听在哪里；其余选项仅记录。`--ip6` 会在 `inspect` 中显示，但不做路由。

## 限制

- `sctp` 按 TCP 处理。
- 端口 1 用来代表“未监听”。
- 用户定义网络上的固定地址（`--ip`、`ipv4_address`）会生效；未指定时，容器之间通过 `127.77.0.n` 访问。子网不做强制。
- `netlink` 显示 `lo` 和容器自己的 `eth0`（含其地址和 MAC）；使用 `network_mode: host` 时显示主机的适配器。
