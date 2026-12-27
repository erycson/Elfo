---
title: 存储
section: 概念
---

# 存储

Elfo 有两个数据世界：guest 自己的文件系统（对容器而言位于 RAM 中）和主机磁盘（卷和 bind mount）。本页解释它们各自如何工作以及如何连接。

## 原则

- guest 内存就是应用程序内存。RAM 中的文件及其上的 `mmap` 存在于加载器的内存中，并在进程结束时消失。其中没有任何内容会写入主机文件，唯一例外是容器的可写层，它会被保存以便 `stop` 和 `start` 之后仍然保留。
- 对位于磁盘上的 guest 文件的写入会写到真实磁盘，行为与真实文件一致。
- 与 Windows 一一对应的操作直接交给 Windows。只有 Windows 所缺少的部分才会被模拟。

## 独立模式

使用 `loader <program>` 时，guest 根目录是程序所在的文件夹，或 `ELFO_ROOT` 中指定的文件夹。除非你通过 `ELFO_TMPFS` 另行指定，否则所有内容都在磁盘上。`ELFO_TMPFS` 是以逗号分隔的、保留在 RAM 中的 guest 路径前缀列表：

```powershell
$env:ELFO_TMPFS = "/tmp,/run"
elfo fixtures\alpine-dyn\busybox sh -c "echo x > /tmp/a"
```

取值为 `/` 会把所有内容放入 RAM。如果没有设置 `ELFO_TMPFS`，所有内容都在磁盘上。

## 容器模式

在 `elfo run <image>` 中，镜像的文件系统被加载到加载器的内存中。有记录的容器（带选项的 `run`、`create`、Compose）会把它的更改保存为可写层（`layer.tar` 和 `layer.changes`），因此 `stop` 和 `start` 之后仍然保留；`rm` 和 `--rm` 会丢弃它。简短形式 `elfo run <image>` 不保留任何内容。在此之前，这些更改占用的是 Windows 页面文件空间，而不是 `-m` 的内存：只要 Windows 有足够空间（物理内存加页面文件），容器就可以写入大于其限制的文件。要共享数据或在 `rm` 之后保留数据，请挂载卷或 bind mount。

### 卷

| 种类 | 语法 | 主机位置 |
| --- | --- | --- |
| 命名卷 | `name:/path` | `ELFO_HOME\volumes\<name>` |
| Bind mount | `D:\data:/path`，或长格式 `type: bind` | 给定的主机文件夹 |
| 匿名卷 | 镜像的 `VOLUME`，或 `-v /path` | `ELFO_HOME\volumes\<64 位十六进制名称>` |
| tmpfs | `tmpfs: /path`、`--tmpfs /path` | 仅 RAM |

规则：

- 命名卷的名称不能为空，不能包含 `/`、`\` 或 `:`，也不能以点开头。在简短语法中，不含斜杠或盘符的源是命名卷；带盘符的（如 `D:\data`）是路径。
- 匿名卷是名称为 64 位十六进制的普通卷，会出现在 `volume ls` 中。它需要一个有名称的容器。`rm` 会保留它；`rm -v` 或 `--rm` 会删除它。
- 除非该位置已经挂载了其他内容，否则镜像的 `VOLUME` 会成为匿名卷。
- tmpfs 挂载是 RAM 中的目录，默认模式 1777。`size`、`mode`、`uid` 和 `gid` 选项会生效；其他挂载标志不改变任何东西。其内容不属于可写层。
- 只读挂载会被强制执行。
- 挂载点在 `/proc/mounts`、`/proc/self/mountinfo`、`df`、`statfs` 和 `st_dev` 中的表现与 Docker 一致：overlay 根目录、`/proc`、`/dev`、`/sys`、cgroup、带大小的 `/dev/shm`、卷和绑定挂载、`/etc/hosts`、`/etc/hostname`、`/etc/resolv.conf` 以及每个 tmpfs（未指定 `size` 时为内存的一半）。

### Copy-up

当具名卷或匿名卷（位于 `ELFO_HOME\volumes` 下）为空、非只读且没有缓存时，Elfo 会像 Docker 那样，用镜像中该挂载点的内容填充它。Bind mount 和只读卷永远不会被触及。

同时运行并挂载同一个卷或文件夹的容器像在 Linux 上一样在那里互通：FIFO、Unix 套接字（包括 `SO_PEERCRED` 和通过 `SCM_RIGHTS` 传递的描述符，其中包括连同监视对象一起传递的 epoll）、`inotify` 监视，以及用 `chmod` 和 `chown` 设置的权限和属主。抽象套接字名称属于网络命名空间，因此只有共享网络命名空间的容器才能访问。`memfd`、`eventfd`、`timerfd`、`inotify` 和 POSIX 消息队列描述符同样可以传递：接收方共享同一份内容、映射、计数器、监视或队列，即使发送方已经结束。容器自身内存文件系统（它不与其他容器共享的 `tmpfs` 或 `/dev/shm`）中的文件同样可以传递：此后两个容器拥有同一个文件，包括映射和读写位置，而文件名仍留在发送方。NFS 卷中的文件和声音设备同样可以传递，即使接收方容器两者都没有。与 Linux 一样，经 `fork` 或 `SCM_RIGHTS` 由多个进程持有的 epoll 是同一个集合：任一进程的注册、修改、删除或取走的 one-shot 事件对所有进程生效。

Windows 上的程序在绑定挂载中做出的改动（编辑器保存文件、`git checkout`、构建）会在监视它的容器中产生 `inotify` 事件，因此文件监视器和热重载可以工作：`IN_CREATE`、`IN_MODIFY`、`IN_CLOSE_WRITE`、`IN_ATTRIB`、`IN_DELETE`、`IN_MOVED_FROM` 和 `IN_MOVED_TO`。Windows 不会告知文件何时被打开或关闭，因此对这些改动，`IN_OPEN` 随第一次写入到来，`IN_CLOSE_WRITE` 在文件静止 100 毫秒后到来；只修改时间且两个时间仍相同的改动按写入上报。当 Windows 上的程序用另一个文件夹替换容器正在使用的文件夹时，新文件夹的权限最迟在十分之一秒后生效。

### 卷驱动选项

`docker volume create --opt` 和 Compose 的 `driver_opts` 接受 Docker `local` 驱动接受的选项：

| 选项 | 挂载 |
| --- | --- |
| `type=tmpfs`、`o=size=,mode=,uid=,gid=` | 内存，由同时挂载该卷的容器共享（第一个容器用其镜像中该路径的内容填充）；最后一个停止时消失 |
| `type=none`、`o=bind`、`device=<文件夹>` | 主机上的文件夹 |
| `type=cifs`、`device=//server/share[/dir]`、`o=username=,password=,domain=,addr=,vers=,port=` | Windows 共享，通过 Windows SMB 客户端访问；未给出 `username` 时使用你当前会话的凭据。445 以外的 `port` 需要 Windows 11 24H2 或 Server 2025。Windows 会协商双方都支持的最新方言：`vers` 高于服务器所支持版本时挂载失败 |
| `type=nfs` 或 `nfs4`、`device=:/export`、`o=addr=,vers=,port=,mountport=,ro,soft,nolock` | 服务器的导出目录，通过 Elfo 自带的 NFS 客户端访问（不需要 Windows 功能或管理员权限） |

驱动不认识的选项在创建卷时被拒绝。

#### NFS

Elfo 支持 NFSv3（含挂载协议，锁使用 NLM）以及 NFSv4.0、4.1 和 4.2，基于 TCP（NFSv3 也支持 UDP，即 `proto=udp`），支持 IPv4 和 IPv6（`addr=fd00::1`、`proto=tcp6`），使用 `AUTH_SYS`；未指定 `vers` 时先尝试版本 4，再尝试版本 3。除非指定 `soft`，挂载均为 `hard`。来宾在每次查找、列目录和读取时看到服务器上文件的当前状态，因此其他客户端的修改立即可见；空的导出目录会收到镜像在挂载点上的文件（指定 `nocopy` 时除外）；打开状态下被删除的文件以 `.nfs…` 名称保留到最后一次关闭；`fcntl` 和 `flock` 锁也会向服务器申请。程序通过共享映射写入的内容在 `msync`、`munmap`、`close` 和退出时送达服务器，并且每 5 秒写回一次。服务器重启后，已持有的锁会在其宽限期内重新取回（版本 4 使用 `CLAIM_PREVIOUS` 和 reclaim 锁，版本 3 使用 NLM reclaim，通过写入验证值的变化发现重启）。在版本 4 中，如果服务器用名称而不是编号表示属主（`root@域名`），`root` 显示为 0；客户端没有对应表的其他名称显示为 65534。与 Linux 一样，基于 UDP 的版本 4 会被拒绝。

##### Kerberos

使用 `o=sec=krb5`、`krb5i`（消息签名）或 `krb5p`（消息加密）时，请求采用 `RPCSEC_GSS`；对 `sec=krb5p:krb5i` 这样的列表取第一项。Elfo 自带 Kerberos 客户端，因此计算机无需加入域，它从 `ELFO_HOME`（默认 `%USERPROFILE%\.elfo`）读取运行 Docker 的 Linux 主机放在 `/etc` 和 `/tmp` 中的文件：

| 文件 | 内容 |
|---|---|
| `krb5.conf` | `default_realm`、各 realm 的 `kdc`（未列出时使用 DNS 中该 realm 的 `_kerberos._tcp` 记录）、`[domain_realm]`、`permitted_enctypes` 和 `dns_lookup_kdc` |
| `krb5.keytab` | 机器的密钥，供 `root` 的请求使用：按 `rpc.gssd` 的方式选择主体 `NAME$`、`root/…`、`nfs/…` 或 `host/…` |
| `krb5cc_<uid>` | 用户 `<uid>` 请求所用的凭据缓存（`kinit -c`）；没有缓存的用户会被拒绝访问 |

服务器的主体为 `nfs/<名称>`：当 `device` 中是域名时（`device=nfs.example.com:/export`）使用该名称，否则使用 DNS 中该地址对应的名称。支持的加密类型为 `aes256-cts-hmac-sha1-96`、`aes128-cts-hmac-sha1-96`、`aes256-cts-hmac-sha384-192`、`aes128-cts-hmac-sha256-128`、`camellia256-cts-cmac` 和 `camellia128-cts-cmac`。当 KDC 将客户端转介到另一个 realm（referral）时会跟随转介，跨 realm 信任中的中间 realm 同样如此。

机器也可以像 `rpc.gssd` 所用的 Kerberos 库那样用证书证明身份（PKINIT）：在 `[libdefaults]` 或 realm 中配置 `pkinit_identities`（`FILE:证书,密钥` 或 `DIR:目录`，PEM 格式，或 `PKCS12:文件`，RSA 或 ECDSA 密钥；PKCS#12 文件以空口令打开，因为无人可询问）和 `pkinit_anchors`，需要时配置 `pkinit_kdc_hostname` 和 `pkinit_dh_min_bits`；相对路径位于 `ELFO_HOME`。当 KDC 提供该方式时使用；主体仍来自 `krb5.keytab`。

## MAP_SHARED 与回写

对磁盘文件的可写 `MAP_SHARED` 映射会在 `munmap`、`msync` 和进程退出时写回文件。私有映射从不回写。

## RAM 文件

`ELFO_TMPFS` 中的文件以及容器自己的文件系统都是 RAM 文件。RAM 文件是一个段列表。每个段是一个 `step` 字节的分页 section，预先使用 `SEC_RESERVE` 保留，并随文件增长而提交。段永远不会移动，因此共享映射为每个段放置一个视图。

来自镜像的文件不会复制到这些段中：在被修改之前一直从映射的镜像读取。

`ELFO_GROWS` 设置段的大小：

| 值 | 含义 |
| --- | --- |
| `kb:N`、`mb:N`、`gb:N` | 段大小，向上取整为 64 KB 的倍数 |
| 未设置 | `mb:2` |

无效的值会打印 `[loader] ELFO_GROWS invalid (<value>); using mb:2`。

内存如何归还：

- 取消链接文件并关闭其最后一个描述符或映射，会关闭其 section。
- 缩小文件的 `ftruncate` 会丢弃整个段。
- 带 `PUNCH_HOLE` 的 `fallocate` 会丢弃整个段。
- `madvise(DONTNEED)` 归还页面；`MADV_FREE` 和 `MADV_REMOVE` 分别映射到 `MEM_RESET` 和打孔操作。

在项目笔记记录的一次测量中，对 256 MB 进行文件操作后，工作集从 262 MB 降到了 6 MB。内核对每个文件收取约 `step/256`（`mb:2` 时为 8 KB）。一个文件最多可以有 400 万个段（`mb:2` 时为 8 TB）。默认的 `mb:2` 是在这些测量中与最佳结果相差不超过 10% 的最小步长；反复映射非常大的文件时，更大的步长会有收益。

RAM 文件的状态存放在由进程树共享的内存中，并由 `fork` 以相同地址继承，因此同一容器的各个进程看到的是相同的 RAM 文件。保存内容的 section 归每个容器的一个专用进程所有，该进程没有线程，从不运行；其他进程在打开文件时获取相应的 section。

!!! note "在容器运行时升级"
    由在内存中保存不同结构的 Elfo 版本启动的容器之间不共享 IPC 和 `tmpfs` 卷，它们的 Unix 套接字也互不相通：对一方来说，另一方的路径或抽象名称上没有人监听（`ECONNREFUSED`），因此也不能通过 `SCM_RIGHTS` 传递描述符。磁盘文件锁、已发布的端口和网络地址由 0.2.3 以来的所有版本共享。如果另一版本的运行中容器挂载了某个 `tmpfs` 卷，再次挂载会被拒绝并给出消息，而不会显示为空卷。升级后请重启旧容器；参见[容器](08-containers.md#其他版本的容器)。

## cache 扩展

`cache` 键是 Elfo 针对 bind mount 的扩展。它在主机文件夹前面增加一个回写缓存，使许多小写入以批量方式到达磁盘。它只在长格式的卷语法中被接受：

```yaml
services:
  app:
    image: app.tar
    volumes:
      - type: bind
        source: D:\data
        target: /data
        cache: 8MB
```

| 形式 | 含义 |
| --- | --- |
| `cache: direct` | 不缓存 |
| `cache: 8MB`（或 `1gb` 等） | 该大小的缓存，日志位于磁盘 |
| `cache: {size: 8MB, storage: file, path: ...}` | 映射形式。`size` 必填。`storage` 为 `file` 或 `ram`。`path` 覆盖日志位置。未知的键会报错。 |

其行为：

- 回写日志默认是 `<volume>\.elfo\cache.bin`（魔数 `ELFOCAC1`），并且在目录列表中隐藏。
- 写入一旦被记入日志即被确认。数据会在空闲时（200 ms）、记录超过 1 s 时、缓存已满时、`fsync` 时以及退出时，以合并后的批次写入文件。
- 日志容量为 `max(size * 2, 256 KB)`。
- 如果加载器意外终止，下一次挂载会重放有效记录并打印警告。
- 使用 `storage: ram` 时日志保存在内存中，因此崩溃后无法恢复。
- 用 `mmap` 映射文件会在容器的所有进程中对该文件关闭缓存。硬链接以及通过 `SCM_RIGHTS` 传递描述符会写出所有内容并关闭缓存。
- 与 Linux 一样，各进程能看到彼此写入的数据。同一时间只有一个进程持有待写数据；另一个进程要读取该卷时，会先请它写出。`fork` 会写出全部数据，之后第一个写入的进程接手。当多个进程同时使用该卷时，它们直接写入磁盘。
- 被信号终止或暂停的进程不会丢失它写过的任何数据。只有整个容器终止时才会留下待恢复的数据。

!!! note "不提供掉电保护"
    日志使得加载器终止后可以恢复。它不能防止掉电。

### 命名层

在带缓存的卷上，由 `open(O_CREAT)` 创建的文件最初只存在于 RAM 中。它会在 1 s 后、缓存已满时、`fsync`、`mmap`、退出时，或基于路径的操作时到达磁盘。一个在此之前就被删除的临时文件永远不会触及 NTFS。

## ELFO_HOME 布局

`ELFO_HOME` 默认为 `%USERPROFILE%\.elfo`。

| 路径 | 内容 |
| --- | --- |
| `images\<name:tag>.tar` | 已存储的镜像。文件名中不安全的字符写作 `+`。每个 tar 旁边有：`.name` 和 `.meta`（缓存的 ID 和大小）。`<name:tag>.flat` 是运行镜像时生成的解包副本。 |
| `volumes\<name>` | 命名卷数据 |
| `meta\volumes\<name>.json`、`meta\networks\<name>.json` | 卷和网络的元数据 |
| `containers\<name>\` | `spec`、`state`、`log`（及 `log.times`）、`compose.json`、`layer.tar` 和 `layer.changes`（可写层）、`anon-volumes`（其匿名卷列表） |
| `layers\` | 运行中的容器已写入、尚未进入其记录的内容（在 AppContainer 中则位于容器自己的临时文件夹） |
| `run\<pid>` | 正在运行的容器的注册表 |
| `projects\<project>\...` | Compose 为以 `content` 或 `environment` 给出的 config 和 secret 生成的文件 |
| `events.jsonl` | 事件日志 |
| `auth.json` | registry 凭据 |
| `tmp\` | 构建用的临时空间 |
