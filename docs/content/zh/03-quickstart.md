---
title: 快速入门
section: 入门
---

# 快速入门

本页假设你已经构建了 `loader.exe`，并下载了静态 BusyBox fixture（参见[安装](install.md)）。命令均为 PowerShell。

## 1. 运行静态二进制文件

`loader <program> [args...]` 会加载一个 ELF 文件并运行它。只有当第一个参数不是已存在的文件时，`run` 或 `build` 这样的子命令名才会被识别。

```powershell
loader fixtures\alpine\busybox echo hi world
```

在这种独立模式下，guest 的根目录是程序所在的文件夹（或 `ELFO_ROOT`），程序写入的文件会写到真实磁盘。设置 `ELFO_TMPFS=/tmp` 则会把 `/tmp` 保留在 RAM 中。参见[存储](storage.md)。

## 2. 从根文件系统构建镜像

可以从一个文件夹（rootfs）加上一个指明 entrypoint 的小型 Compose 文件来构建镜像。

```powershell
# rootfs\bin\busybox is the static busybox
@'
services:
  app:
    entrypoint: /bin/busybox
'@ | Set-Content build.yml

loader build rootfs build.yml -o app.tar
```

该命令会打印类似 `[loader] image app.tar: <n> entries` 的一行。运行它：

```powershell
@'
services:
  app:
    image: app.tar
'@ | Set-Content run.yml

loader run app.tar -f run.yml sh -c "echo hello; exit 3"
```

guest 的退出码就是 `loader` 的退出码（此处为 3）。

## 3. 从 Dockerfile 构建

Dockerfile 可以以 `FROM scratch` 开头：

```dockerfile
FROM scratch
COPY busybox /bin/busybox
ENTRYPOINT ["/bin/busybox"]
```

构建它，在本地存储中给它起一个名字，然后像运行 Docker 容器一样运行它：

```powershell
loader build -t bb .\context
loader run --name a -e X=42 bb sh -c 'echo v=$X; exit 3'
loader ps -a
loader logs a
loader inspect -f "{{.State.ExitCode}}" a
loader wait a
loader rm a
```

`run` 和 `create` 会像 Docker 那样拉取缺失的镜像（默认 `--pull missing`，另有 `always` 和 `never`）。`run <image> -f compose.yml` 这种形式只使用本地存储：请先执行 `loader pull`。

## 4. 启动 Compose 项目

```powershell
loader compose -f compose.yml -p proj up -d
loader compose -f compose.yml -p proj ps
loader compose -f compose.yml -p proj logs
loader compose -f compose.yml -p proj down
```

假设有一个名为 `db` 的服务，`ps` 会列出一个名为 `proj-db-1`、状态为 `Up` 的容器。同一项目网络上的服务可以通过名称互相访问。参见 [Compose](compose.md) 和[网络](networking.md)。

## 后续步骤

- [工作原理](how-it-works.md)解释了二进制文件运行时发生的事情。
- [隔离](isolation.md)解释了容器可以访问什么。
- [配置](configuration.md)列出了每一个环境变量。
