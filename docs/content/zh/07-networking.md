---
title: 网络
section: 概念
---

# 网络

Elfo 不创建虚拟网络适配器。guest 的套接字是真正的 Winsock 套接字。加载器转换端口和地址，并经由 loopback 传输容器之间的流量：容器看到自己的接口、地址和路由，也看到与它通信的一方的地址。

## 端口

guest 看到的是它自己的端口号，Elfo 会把它们映射到主机端口。

- 发布端口 `8080:80` 把主机端口 8080 映射到 guest 端口 80。guest 在 80 上监听，`getsockname`、`accept` 和 `recvfrom` 都报告 80。
- 未发布的端口会获得由系统选择的空闲端口。它只能由容器自身通过 guest 端口号访问。
- 使用 `network_mode: host` 时，guest 直接使用主机端口号。

guest 到真实端口的映射表保存在容器各进程共享的内存中。反向映射表由每个进程各自保存。

端口语法接受范围、前置的地址（`ip:host:guest`、`[::1]:host:guest`、`ip::guest`）以及协议后缀 `tcp`、`udp` 或 `sctp`。TCP 和 UDP 是两张独立的表，地址限定主机端口监听的位置（长格式中为 `host_ip`）。SCTP 拥有独立于 TCP 的端口：发布 `sctp` 端口后，其他容器可经由网关或本机地址访问它；Windows 程序无法使用 SCTP，因此不会为它们创建监听。长格式中的 `mode`、`name` 和 `app_protocol` 会被接受并忽略。`-P` 将镜像的 `EXPOSE` 端口和 `expose` 发布到主机的空闲端口。

对同一地址进行大量短连接之后，连接仍然可用，与 Linux 一致：Windows 按顺序分配本地端口，不会跳过仍处于 `TIME_WAIT` 的端口，并且大约 1.6 万个之后就会用尽。这种情况下，Elfo 会新建一个套接字，绑定到 Windows 端口范围以下的随机端口，然后重新连接。

在回环地址上，`connect` 会立即得到结果：连接无人监听的端口大约一毫秒就被拒绝（Windows 原本会在 2 秒内反复重发 SYN），非阻塞套接字在调用返回时就已经可写。

容器连接自身的 `127.0.0.1` 或 `::1` 的 TCP 连接实际经由 `AF_UNIX` 套接字传输，Windows 上它比 TCP 环回快数倍。程序看到的仍是 TCP：地址、选项、`poll` 事件和连接重置都一样。已发布的端口、其他容器以及本容器的其他地址仍照常使用 TCP。

## 网络模式

| 模式 | 行为 |
| --- | --- |
| 默认或 `bridge` | 每个网络一个接口及其地址；默认的 `bridge` 网络是 `172.17.0.0/16` |
| `host` | guest 端口就是主机端口 |
| `none` | 只有 `lo`：loopback 和未指定地址可用；其他一律以 `ENETUNREACH` 失败 |
| `internal` 网络 | 可访问其所在网络的容器及其网关；除此之外均以 `ENETUNREACH` 失败。AppContainer 仅具有 `privateNetworkClientServer` capability |

所有网络都是 internal 的容器不发布任何端口。当服务的所有网络都是 internal 时，该服务被视为 `internal`。服务引用了未声明的网络会报错。

## 地址与网络

每个容器至少在一个网络上，并从该网络的子网取得地址，与 Docker 一样。

- 不带 `--network` 的 `docker run` 使用默认的 `bridge`（`172.17.0.0/16`，网关 `.1`）。没有 `--subnet` 的用户网络取得下一个空闲地址段（`172.18.0.0/16` 等），没有子网的 `--ipv6` 取得一个 `fd00::/8` 子网。
- 没有固定地址时，容器取子网中最小的空闲地址（`ip_range` 缩小范围；网关和 `aux_addresses` 不会分配）。`--ip`、`--ip6`、`ipv4_address` 和 `ipv6_address` 要求网络创建时指定了子网，已被使用的地址会被拒绝。
- IPv6 地址与 IPv4 地址一样工作：容器通过它们互相访问，`accept` 和 `recvfrom` 报告它们，DNS 为它们回答 `AAAA`。
- 每个网络是一个接口（`eth0`、`eth1` 等，或 `interface_name`、`com.docker.network.endpoint.ifname` 指定的名称），带有 MAC、MTU 和链路本地地址。`ip addr`、`ip route`、`/proc/net/route`、`/proc/net/dev`、`/proc/net/if_inet6`、`/proc/net/ipv6_route` 和 `/sys/class/net` 都会显示它们，并带有容器套接字收发的字节数和包数。
- `/proc/net/tcp`、`tcp6`、`udp`、`udp6`、`unix` 和 `sock_diag` 列出网络命名空间中的套接字及其队列，先关闭的 TCP 连接会在 `TIME_WAIT` 中保留 60 秒，因此 `netstat` 和 `ss`（busybox 与 iproute2）可用，`-p` 会给出持有各套接字的容器进程。使用 `network_mode: host` 时还会列出 Windows 的 TCP 和 UDP 套接字。与 Linux 一样，只有当该连接和新套接字都设置了 `SO_REUSEADDR`（或都设置了 `SO_REUSEPORT`）时，才能再次 bind 处于 `TIME_WAIT` 连接的端口。
- 端口的占用规则与 Linux 相同：在同一容器中，`0.0.0.0:P` 已绑定时再绑定 `127.0.0.1:P` 会得到 `EADDRINUSE`。同一用户的 TCP 和 UDP 套接字若都设置了 `SO_REUSEPORT` 则共享端口，设置了 `SO_REUSEADDR` 的 UDP 套接字也是如此，在同一容器内以及同一网络的各容器之间均适用。
- 宿主机通过发布的端口访问容器，容器看到的调用方是网关。
- 容器访问本机程序的方式与 Linux 宿主机上相同：通过其网关和本机自身的地址（仅限在所有地址上监听、而非只监听回环的程序）；使用 `network_mode: host` 时还可通过回环。`--add-host host.docker.internal:host-gateway`（或 `extra_hosts`）为默认 bridge 的网关命名。为此使用的套接字由加载器在 AppContainer 之外创建；不会改动 Windows 防火墙及其设置。
- `--network container:x`（与 `--net`、API 的 `HostConfig.NetworkMode` 以及 Compose 的 `network_mode: container:x` 或 `service:x` 相同）加入 `x` 的网络命名空间：两者共享主机名、网络接口、`localhost` 和端口，`/etc/hosts`、`/etc/hostname` 和 `/etc/resolv.conf` 是相同的文件，一方写入的内容另一方可见。其中一个容器监听的端口，对其他容器而言已被占用（`EADDRINUSE`），规则与 Linux 相同：同一用户、且全部设置了 `SO_REUSEPORT` 的套接字可以共用该端口，设置了 `SO_REUSEADDR` 的 UDP 套接字也可以。当 `x` 停止或重新启动时，加入它的容器与 Docker 一样只剩回环接口，直到自身重新启动，并释放它正在监听的已发布端口。`inspect` 显示 `container:<x 的 id>`。容器启动时 `x` 必须在运行，`-p`、`-P`、`--expose`、`--hostname`、`--dns`、`--add-host`、`--mac-address`、`--link`、`--ip` 和 `--network-alias` 会以 Docker 的消息被拒绝。加入的容器中程序监听的端口，可通过 `x` 为该端口发布的端口访问。
- `ping` 和 `ping6` 可用，支持数据报 ICMP 套接字和原始套接字（需要 `NET_RAW`，可用 `--cap-drop` 去除）。容器和网关由加载器应答；其他目标通过 Windows 的 ICMP 函数询问，无需管理员权限。应答中的生存时间来自 Windows（IPv6 下 Windows 不提供，记为 64），原始套接字只发送回显请求。

到某个容器地址的连接会被路由到它实际监听的宿主机端口。映射保存在名为 `Local\elfo-net-<hash>` 的共享内存段中。无人监听的端口会拒绝连接，子网中未使用的地址不可达（`EHOSTUNREACH`），没有共同网络的容器互相访问不到。

## 名称解析

在容器中，Elfo 像 Docker 一样用自己的 `/etc/hosts`、`/etc/hostname` 和 `/etc/resolv.conf` 覆盖镜像自带的文件。没有 `hostname` 时，容器的主机名是它的短 id。

- 在用户网络上，`/etc/resolv.conf` 指向内置 DNS 服务器 `127.0.0.11`。它为共享网络上对端的容器名、服务名、别名和 id 回答 `A`、`AAAA` 和 `PTR`，其他名称转发给 `dns` 指定的或宿主机的服务器。它通过 UDP 和 TCP 应答（UDP 放不下的应答会被截断）。
- `/etc/hosts` 与 Docker 写的一致：回环和组播条目、`extra_hosts`，以及容器每个地址对应的一行主机名。其他容器不在其中：它们的名称来自 DNS。
- 默认的 `bridge` 网络上没有名称，与 Docker 一样：只有 `--link` 会添加，写成 `/etc/hosts` 中的行。在用户网络上，`--link` 和 Compose 的 `links` 在 DNS 中添加别名。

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

这里 `web` 把 `db` 解析为它在 `back` 上的地址并连接；宿主机通过 8080 端口访问 `web`。

## Docker 网络命令

`network create`、`ls`、`inspect`、`rm`、`connect`、`disconnect` 和 `prune` 可用，数据保存在 `ELFO_HOME\meta\networks`。`create` 支持 `--driver`、`--subnet`、`--gateway`、`--ip-range`、`--aux-address`、`--ipv6`、`--ipv4=false`、`--internal`、`--attachable`、`--label` 和 `-o`；Compose 的 `ipam.config` 和 `enable_ipv6` 作用相同。重叠的子网会被拒绝。

| 驱动 | 行为 |
| --- | --- |
| `bridge` | 默认 |
| `macvlan`、`ipvlan` | 容器有自己的地址，不发布端口。检查 `parent`、`macvlan_mode`、`ipvlan_mode` 和 `ipvlan_flag`；`private` 和 `vepa` 模式使容器互相隔离 |
| `host`、`null` | 只有预定义的 `host` 和 `none` 网络 |
| `overlay` | 返回 Docker 在非 swarm 管理节点上的错误 |

`network connect` 支持 `--ip`、`--ip6`、`--link-local-ip`、`--link`、`--alias` 和 `--driver-opt`。驱动选项（`-o`、Compose `driver_opts`）中，`enable_icc=false` 阻止容器互相访问，`enable_ip_masquerade=false` 阻止访问外部，`host_binding_ipv4` 设置未指定地址的端口监听在哪里，`com.docker.network.driver.mtu` 设置 MTU，`com.docker.network.container_iface_prefix` 设置接口名称。按端点生效的有 `com.docker.network.endpoint.ifname` 和 `com.docker.network.endpoint.sysctls`。其他选项仅记录。

## 限制

- SCTP（一对一和一对多套接字，保留消息边界、流和载荷协议，可与 fork 出的进程共享）可在进程和容器之间使用。`sctp_getpaddrs`、`sctp_getladdrs`、`SCTP_STATUS` 和对端地址选项的结果与 Linux 一致，位于多个网络的两端之间的关联，每个地址对应一条路径：通过心跳监视各路径，某条丢失时数据改走另一条；`sctp_bindx`、`sctp_connectx` 和地址变更通知均可用。
- `macvlan` 和 `ipvlan` 容器只能被本机的容器访问：要让它们出现在物理网络上，需要在 Windows 中安装网络适配器驱动。
- 使用 `network_mode: host` 时，`netlink` 和 `/proc/net` 显示宿主机的适配器；Windows 自身的套接字不带所属进程和队列。其他进程的 `/proc/<pid>/fd` 只列出它的套接字。Windows 不会给出等待接受的连接数，因此有连接等待的监听套接字显示 1。
