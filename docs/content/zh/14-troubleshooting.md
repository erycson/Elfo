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

## Chromium 与 Playwright

无头 Chromium 可以单独运行，也可以由 Playwright 启动，前提是按 Docker 的要求启动：

```powershell
elfo run --rm my-playwright-image chrome-headless-shell --no-sandbox --disable-gpu --dump-dom https://example.com
```

- 必须使用 `--no-sandbox`，与没有 `--cap-add SYS_ADMIN` 或 `--security-opt seccomp=unconfined` 的 Docker 相同：容器不能创建用户命名空间。没有它，Chromium 会以 `Running as root without --no-sandbox is not supported` 结束；使用其他用户时则是 `No usable sandbox!`。Playwright 会自动传入该选项，除非 `chromiumSandbox` 为 `true`。在 Elfo 中，这两个选项不能让沙箱工作。
- `/dev/shm` 为 64 MiB。页面较大时，请使用 `--shm-size 1g`、`--ipc=host` 或 Chromium 的 `--disable-dev-shm-usage`。
- 使用 `--memory` 时，请给 1 GB 或更多：容器写入其根目录的文件也计算在内。
- 关于 D-Bus、udev、`vaapi` 和蓝牙的消息在容器中是正常的，Chromium 会继续运行。

## 某个 syscall 未实现

Elfo 只实现了 Linux 系统调用接口的一部分。如果程序因缺少 syscall 或功能而失败，请参见[兼容性](compatibility.md)。使用 `LOADER_TRACE` 查看失败的调用。

## 孤儿进程和过期记录

- 当 job 关闭时，Job Object 会杀死容器的所有进程，因此容器不应比启动它们的加载器存活得更久。
- 对于已不存在的进程，`ELFO_HOME\run\<pid>` 中的记录会在下次 Elfo 列出容器时被清理，这些容器会以退出码 137 记录。
- 如果需要手动清理，请使用 `elfo kill <name>` 或 `elfo rm -f <name>` 停止容器。

## `fork` 或 `open` 报错 "Cannot allocate memory"

容器内的各进程共享一块固定大小的内存区域，存放大家都要看到的内容（RAM 文件的名称、打开的文件、套接字、进程）。当它用满时，`fork`、`open`、`mkdir`、`link`、`rename` 等返回 `ENOMEM`，容器继续运行；结束一些进程或删除一些文件即可腾出空间。在加载器内部崩溃的进程会打印其消息，并像收到 `SIGABRT` 一样结束（退出码 134），不会让其他进程停住。

## 杀毒软件

Elfo 会在内存中重写机器码并运行向量化异常处理程序，某些安全产品可能会对此告警。如果某个产品阻止或拖慢了加载器，请为包含 `elfo.exe` 的文件夹添加排除项。这是一般性的预防措施；仓库中没有记录特定的产品。

## guest 中的内存错误

访问映射文件末尾之后或任何映射之外内存的 guest 会像在 Linux 上一样收到 `SIGBUS` 或 `SIGSEGV`；没有处理程序时以退出码 135 或 139 终止。请使用 `LOADER_TRACE` 运行以找出该访问。在设有内存限制的容器中，以 137 退出的进程是被 OOM killer 杀死的。

## 容器无法访问另一个服务

- 服务必须共享一个网络，并且它们都不能使用 `network_mode: none`。
- 请使用服务名称或别名，而不是 IP：未设置 `ipv4_address` 时，容器取得子网中的一个空闲地址，该地址可能改变。
- 没有在监听的服务会产生 "connection refused"。
