---
title: 安装
section: 入门
---

# 安装

Elfo 需要从源码构建，没有安装程序。

## 要求

- 64 位 Windows 主机。隔离层使用 AppContainer 和 Job Object，它们是 Windows 8 及更高版本的功能；该项目是在 Windows 11 上开发的。
- 支持 2024 edition 的 Rust 工具链（`Cargo.toml` 中的 `edition = "2024"`）。
- 可选，用于测试 fixture：安装了 `ziglang` 包的 Python，以及用于下载 Alpine 软件包的网络访问。

!!! note "未经验证"
    仓库中没有任何地方声明最低 Windows 和 Rust 版本。上面的取值是根据 API 和 Cargo edition 推断出来的。

## 从源码构建

Cargo 包名为 `loader`，二进制文件为 `loader.exe`。

```powershell
cargo build --release
```

构建结果是 `target\release\loader.exe`。可以把它复制到任意位置，或把它所在的文件夹加入 `PATH`。本文档其余部分用 `loader` 指代这个可执行文件。

该 crate 依赖 `flate2`、`iced-x86`、`ruzstd`、`saphyr`、`serde_json`、`tar` 和 `windows-sys`。Cargo 会下载它们。

## 测试 fixture

测试套件会运行真实的 Linux 二进制文件。fixture 有两种。

### 由 C 编译的程序

小型 C 程序位于 `fixtures\musl`（静态，链接 musl）和 `fixtures\nolibc`（独立运行，无 libc）。它们使用 Zig 作为 C 交叉编译器，目标为 `x86_64-linux-musl`。不需要 `gcc` 或 `clang`。

```powershell
python -m pip install ziglang
.\fixtures\build.ps1
```

该脚本会就地编译每个 `.c` 文件，并打印每个结果的大小。

### Alpine 二进制文件

BusyBox、musl、PHP 和 Python 来自 Alpine Linux v3.21。它们按需下载，不会提交到 git。

```powershell
.\fixtures\alpine\fetch.ps1        # static busybox
.\fixtures\alpine-dyn\fetch.ps1    # dynamic busybox and ld-musl
python fixtures\alpine-php\fetch.py
python fixtures\alpine-py\fetch.py
```

当这些文件缺失时，需要这些二进制文件的测试会被跳过，并给出提示信息。

## 验证安装

运行 fixture 中的一个静态二进制文件：

```powershell
.\target\release\loader.exe fixtures\alpine\busybox echo hi world
```

预期输出：

```text
hi world
```

运行测试套件和 lint 检查：

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```

不带参数时，`loader` 会打印其用法：

```text
usage: loader <program> [args...] | build <rootfs> <compose.yml> -o <image> | run <image> [-f compose.yml] [args...]
```

!!! note "Git Bash"
    在 Git Bash 中，传递以 `/` 开头的参数时，请设置 `MSYS_NO_PATHCONV=1`。否则 shell 会把它们改写成 Windows 路径。参见[故障排查](troubleshooting.md)。
