---
title: 安装
section: 入门
---

# 安装

没有安装程序。已发布的版本在 [Releases 页面](https://github.com/erycson/Elfo/releases)（`elfo.exe` 或 zip，附 SHA-256 校验和）；从源码构建见下文。

## 要求

- 64 位 Windows 主机：Windows 10 1803 或更高版本（在 Windows 11 上开发和测试）。内存管理器使用该版本引入的 NT 内存占位符（placeholder）。
- Rust 1.89 或更高版本（2024 edition）。
- 可选，用于测试 fixture：安装了 `ziglang` 包的 Python，以及用于下载 Alpine 软件包的网络访问。

## 从源码构建

Cargo 包名为 `elfo`，二进制文件为 `elfo.exe`。

```powershell
git clone https://github.com/erycson/Elfo
cd Elfo
cargo build --release
```

构建结果是 `target\release\elfo.exe`。可以把它复制到任意位置，或把它所在的文件夹加入 `PATH`。本文档其余部分用 `elfo` 指代这个可执行文件。

该 crate 依赖 `camellia`、`flate2`、`iced-x86`、`num-bigint`、`p12-keystore`、`png`、`ring`、`rustls`、`rustls-webpki`、`ruzstd`、`saphyr`、`saphyr-parser`、`serde_json`、`tar`、`windows-sys` 和 `x11rb-protocol`。Cargo 会下载它们。

Elfo 以 MIT 许可证发布（见 `LICENSE` 文件）。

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
.\target\release\elfo.exe fixtures\alpine\busybox echo hi world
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

与 Docker 一样，`elfo --help` 列出命令，`elfo 命令 --help` 显示某个命令的用法和选项，`elfo --version` 打印版本号。

!!! note "Git Bash"
    在 Git Bash 中，传递以 `/` 开头的参数时，请设置 `MSYS_NO_PATHCONV=1`。否则 shell 会把它们改写成 Windows 路径。参见[故障排查](troubleshooting.md)。
