---
title: 故障排查
section: 参考
---

# 故障排查

## 以 / 开头的路径被改写（Git Bash）

Git Bash 会把 `/nonexistent` 这样的参数转换为 `C:/Program Files/Git/nonexistent`。请禁用该转换：

```bash
export MSYS_NO_PATHCONV=1
elfo fixtures/alpine/busybox ls /nonexistent
```

PowerShell 不会这样做。

## 容器无法读写主机文件夹

guest 只能通过已声明的卷和 bind mount 访问主机文件（见[隔离](isolation.md)）。这些之外的路径会以访问错误失败。请检查：

- 该文件夹已列在 `volumes`（或 `--volume`、`--mount`）中。
- 路径是绝对路径，并且不使用 `..`。
- 卷内的符号链接没有指向卷之外。

AppContainer 还需要从它能读取的位置运行加载器可执行文件。为此 Elfo 会把 `elfo.exe` 复制到 AppContainer 配置文件夹中。如果启动容器时看到访问错误，可以尝试 `ELFO_SANDBOX=1`（仅 Job Object）来判断 AppContainer 是否是原因。

## 关闭隔离进行调试

```powershell
$env:ELFO_SANDBOX = "0"
elfo run app.tar
```

`ELFO_SANDBOX=0` 会移除 AppContainer 和 Job Object。用它来区分隔离问题和翻译问题，然后再把它重新打开。

## 跟踪

```powershell
$env:LOADER_TRACE = "1"
elfo fixtures\alpine\busybox echo hi 2> trace.log
```

加载器会向 stderr 打印 `[trace]` 行。要比较两条拦截路径，请设置 `ELFO_NO_TRAMP=1`。

## 某个 syscall 未实现

Elfo 只实现了 Linux 系统调用接口的一部分。如果程序因缺少 syscall 或功能而失败，请参见[兼容性](compatibility.md)。与 Linux 一样，不会打印任何内容：程序会收到一个 errno，通常是 `ENOSYS`。设置 `LOADER_TRACE` 可查看该调用。

## 程序立即结束，或得不到输入

与 Docker 一样，没有 `-i` 时 `run` 的程序得不到输入：读取管道（`... | elfo run`）的 shell 或程序需要 `-i`，终端中的 shell 需要 `-it`。

## "another version of Elfo started it, restart it with this one"

该容器由另一个版本的 Elfo 启动。请停止它并用当前版本启动。参见[其他版本的容器](containers.md#其他版本的容器)。

## 孤儿进程和过期记录

- 容器的各进程随其第一个进程一起结束，`ELFO_SANDBOX=0` 时也一样。在其他模式下，启动器结束时 Job Object 也会结束它们。启动容器的客户端或窗口可以消失：容器继续运行。
- 对于已不存在的进程，`ELFO_HOME\run\<pid>` 中的记录会在下次 Elfo 列出容器时被清理，这些容器会以退出码 137 记录。
- 如果需要手动清理，请使用 `elfo kill <name>` 或 `elfo rm -f <name>` 停止容器。

## `fork` 或 `open` 报错 "Cannot allocate memory"

容器内的各进程共享一块固定大小的内存区域，存放大家都要看到的内容（RAM 文件的名称、打开的文件、套接字、进程）。当它用满时，`fork`、`open`、`mkdir`、`link`、`rename` 等返回 `ENOMEM`，容器继续运行；结束一些进程或删除一些文件即可腾出空间。在加载器内部崩溃的进程会打印其消息，并像收到 `SIGABRT` 一样结束（退出码 134），不会让其他进程停住。

## 卷中的目录无法重命名，或某个名称短暂消失

只要目录中有任何内容处于打开状态，NTFS 就拒绝重命名该目录（`STATUS_ACCESS_DENIED`，0xC0000022）。Elfo 会把容器进程打开的内容先移开，重命名目录，再放回原处，因此在 NTFS 上 `rename` 与 Linux 上一样可用。仍有以下例外：

- Windows 程序在没有 `FILE_SHARE_DELETE` 的情况下打开的文件（许多编辑器和 Office 如此）无法移动：约 50 ms 后 guest 得到 `EBUSY`。请关闭该程序或其中的文件。
- 其他文件系统（FAT、exFAT、部分网络共享）没有这些步骤：含有已打开文件的目录会返回 `EACCES`，`O_TMPFILE` 的文件也无法获得名称。
- 对两个文件执行 `RENAME_EXCHANGE` 时，任何名称都不会缺少文件。涉及目录时，以及重命名正在使用的目录时，需要多个步骤：容器的进程会等到最后一步完成，但 Windows 程序可能看到某个名称暂时缺失。如果执行操作的进程在两步之间结束，它在这些名称旁边留下的记录会在下一次查看时用于完成或撤销该操作：查找缺失的名称，或列出其所在文件夹（两个文件的名称始终存在，会在列出文件夹时处理）。断电可能丢失该记录，此时卷的顶层会留下以 `.elfo~` 开头的名称，guest 看不到它：请在 Windows 中改回原名。
- Windows 程序打开且不允许他人删除（没有 `FILE_SHARE_DELETE`）的文件会保留其名称：NTFS 用任何调用都会拒绝 `unlink`、重命名该文件、用另一个文件覆盖它以及重命名其上层文件夹，guest 得到 `EBUSY`。Linux 则会立即移除名称。允许删除共享的程序（容器的文件就是这样打开的）不影响任何 Linux 行为。
- 为指向目录的链接再取一个名称（对符号链接执行 `ln`、`linkat`）：当 Elfo 可以创建 Windows 原生链接时（开发者模式或管理员），NTFS 拒绝为其添加第二个名称。Elfo 会先把该链接换成只有 Elfo 能跟随的链接，目标、所有者和时间保持不变。这不是单个原子步骤，并且此后 Windows 程序不再跟随该链接。

## 杀毒软件

Elfo 会在内存中重写机器码并运行向量化异常处理程序，某些安全产品可能会对此告警。如果某个产品阻止或拖慢了加载器，请为包含 `elfo.exe` 的文件夹添加排除项。这是一般性的预防措施；仓库中没有记录特定的产品。

## 首次访问卷中的文件很慢

程序遍历卷或 bind mount 中的大量文件时，第一次每个文件需要几毫秒，第二次只需其中的一小部分。这通常是宿主机上的实时文件扫描程序造成的：文件写入后首次被打开时，它会检查该文件。镜像中的文件不会逐个经过扫描，因为容器把它们保存在内存中。

判断方法：用原生 Windows 程序读取同一文件夹两次。如果它的第一遍也慢而第二遍快，则耗时来自扫描程序，而不是 Elfo。`LOADER_TRACE=calls` 在容器内显示同样的情况：时间花在打开文件上（调用 257），并且只出现在第一次运行中。

是否将某个文件夹排除在扫描之外，或把卷放在 Dev Drive 上，由该机器的管理员决定。

## 多个进程同时访问卷中的文件

Windows 逐个打开同一文件夹中的文件。在用于这些测量的机器上，普通 Windows 程序每秒可打开同一文件夹中的 22,000 到 24,000 个文件，无论是 8 个还是 16 个进程；若每个进程使用自己的文件夹，8 个进程可达 73,000 个，16 个进程可达 126,000 个。修改文件（创建、写入、关闭）则受整个卷的限制：即使各用一个文件夹，8 个普通 Windows 进程合计也只有单个进程的 2.9 倍。

容器在命名卷或 bind mount 上受到同样的限制。请把多个进程同时读取的文件分散到多个文件夹，例如每个 worker 一个，并把临时创建后即丢弃的文件放在内存中：容器的根目录和 `tmpfs` 不受此限制。

## guest 中的内存错误

访问映射文件末尾之后或任何映射之外内存的 guest 会像在 Linux 上一样收到 `SIGBUS` 或 `SIGSEGV`；没有处理程序时以退出码 135 或 139 终止。请使用 `LOADER_TRACE` 运行以找出该访问。在设有内存限制的容器中，以 137 退出的进程是被 OOM killer 杀死的。

如果程序自身没有限制，却被告知内存不足（`ENOMEM`，新线程则为 `EAGAIN`），说明已达到 Elfo 外围 Windows Job 的限制，或达到了本机页面文件的上限。

## 设有内存限制的容器在写文件时以 137 退出

容器写入自身根文件系统的文件不计入 `--memory`，正如 Linux 上的页缓存不计入一样：它们占用 Windows 的 RAM 和页面文件，因此只要 Windows 还有空间，容器就能写入大于其限制的文件。与 Linux 一样，计入限制的是 `tmpfs` 挂载、`/dev/shm` 和 memfd 中的内容，以及共享匿名内存：在这些位置写入量超出限制的进程会以退出码 137 被杀死。在这些位置写大型临时文件的程序需要更高的限制，或者把文件放在容器的根文件系统或卷中。

## 容器无法访问另一个服务

- 服务必须共享一个网络，并且它们都不能使用 `network_mode: none`。
- 请使用服务名称或别名，而不是 IP：未设置 `ipv4_address` 时，容器取得子网中的一个空闲地址，该地址可能改变。
- 没有在监听的服务会产生 "connection refused"。
