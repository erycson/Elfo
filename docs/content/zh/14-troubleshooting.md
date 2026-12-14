---
title: 故障排查
section: 参考
---

# 故障排查

## 以 / 开头的路径被改写（Git Bash）

Git Bash 会把 `/nonexistent` 这样的参数转换为 `C:/Program Files/Git/nonexistent`。请禁用该转换：

```bash
export MSYS_NO_PATHCONV=1
loader fixtures/alpine/busybox ls /nonexistent
```

PowerShell 不会这样做。

## 容器无法读写主机文件夹

guest 只能通过已声明的卷和 bind mount 访问主机文件，这些由文件代理打开。这些之外的路径会以访问错误失败。请检查：

- 该文件夹已列在 `volumes`（或 `--volume`、`--mount`）中。
- 路径是绝对路径，并且不使用 `..`。
- 卷内的符号链接没有指向卷之外。

AppContainer 还需要从它能读取的位置运行加载器可执行文件。为此 Elfo 会把 `loader.exe` 复制到 AppContainer 配置文件夹中。如果启动容器时看到访问错误，可以尝试 `ELFO_SANDBOX=1`（仅 Job Object）来判断 AppContainer 是否是原因。

## 关闭隔离进行调试

```powershell
$env:ELFO_SANDBOX = "0"
loader run app.tar
```

`ELFO_SANDBOX=0` 会移除 AppContainer 和 Job Object。用它来区分隔离问题和翻译问题，然后再把它重新打开。

## 跟踪

```powershell
$env:LOADER_TRACE = "1"
loader fixtures\alpine\busybox echo hi 2> trace.log
```

加载器会向 stderr 打印 `[trace]` 行。要比较两条拦截路径，请设置 `ELFO_NO_TRAMP=1`。

## 某个 syscall 未实现

Elfo 只实现了 Linux 系统调用接口的一部分。如果程序因缺少 syscall 或功能而失败，请参见[兼容性](compatibility.md)。使用 `LOADER_TRACE` 查看失败的调用。

## 孤儿进程和过期记录

- 当 job 关闭时，Job Object 会杀死容器的所有进程，因此容器不应比启动它们的加载器存活得更久。
- 对于已不存在的进程，`ELFO_HOME\run\<pid>` 中的记录会在下次 Elfo 列出容器时被清理，这些容器会以退出码 137 记录。
- 如果需要手动清理，请使用 `loader kill <name>` 或 `loader rm -f <name>` 停止容器。

## 杀毒软件

Elfo 会在内存中重写机器码并运行向量化异常处理程序，某些安全产品可能会对此告警。如果某个产品阻止或拖慢了加载器，请为包含 `loader.exe` 的文件夹添加排除项。这是一般性的预防措施；仓库中没有记录特定的产品。

## guest 中的内存错误

访问映射文件末尾之后或任何映射之外内存的 guest 会像在 Linux 上一样收到 `SIGBUS` 或 `SIGSEGV`；没有处理程序时以退出码 135 或 139 终止。请使用 `LOADER_TRACE` 运行以找出该访问。在设有内存限制的容器中，以 137 退出的进程是被 OOM killer 杀死的。

## 容器无法访问另一个服务

- 服务必须共享一个网络，并且它们都不能使用 `network_mode: none`。
- 请使用服务名称或别名，而不是 IP：未设置 `ipv4_address` 时，地址是 `127.77.0.n`，并取决于服务在文件中的位置。
- 没有在监听的服务会产生 "connection refused"。
