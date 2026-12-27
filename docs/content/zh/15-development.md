---
title: 开发
section: 参考
---

# 开发

## 构建、测试、lint

```powershell
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
```

提交之前，`cargo clippy --all-targets -- -D warnings` 必须通过。需要 Alpine 二进制文件的测试在这些二进制文件缺失时会被跳过（参见[安装](install.md)）。

某些源文件使用 CRLF 换行符。用脚本编辑时，请保持每个文件原有的换行符。

## 测试

单元测试位于代码旁边。集成测试位于 `tests\`；它们针对 fixture 运行真实的 `elfo` 二进制文件（`env!("CARGO_BIN_EXE_elfo")`），并把 `ELFO_HOME` 设置为临时文件夹。共享的辅助函数位于 `tests\common\mod.rs`：`fixture`、`run_loader` 和 `describe`。

测试文件涵盖主要领域：`busybox`、`busybox_dyn`、`musl`、`nolibc`、`php`、`python`、`jit`、`junction`、`threads`、`signals`、`processes`、`tmpfork`、`pid`、`pty`、`terminal`、`run_flags`、`files`、`links`、`permissions`、`locks`、`fifo`、`inotify`、`sysv`、`scm`、`cache`、`cache_stores`、`cache_buildkit`、`overlay`、`chroot`、`network`、`network_if`、`ports`、`sandbox`、`image`、`images`、`registry`、`engine`、`compose`、`compose_keys`、`compose_project`、`health`、`resources`、`stores`、`proclinks`、`small_syscalls`、`personality`、`forkmany`、`forkcrowd`、`filerace`、`renames`、`ptrace`、`attach`、`memory_charge`、`commit_limit`、`jobs` 和 `cut`。

## Fixture

| 文件夹 | 内容 |
| --- | --- |
| `fixtures\musl` | 针对 musl 静态编译的 C 程序 |
| `fixtures\nolibc` | 独立运行的 C 程序 |
| `fixtures\alpine`、`alpine-dyn` | 来自 Alpine v3.21 的 BusyBox（静态和动态） |
| `fixtures\alpine-php`、`alpine-py` | 带依赖的 PHP 8.3 和 Python 3.12 |

`fixtures\build.ps1` 使用 `python -m ziglang cc` 为 `x86_64-linux-musl` 编译 C 程序。下载的 Alpine 文件不会提交。

## 仓库布局

`src\` 中每个模块一行。

| 模块 | 用途 |
| --- | --- |
| `afd` | 通过 NTDLL 的 AFD poll 等待套接字 |
| `alu` | 带标志位的 x86 整数运算，用于带 `fs` 前缀的模拟 |
| `api`, `api/*` | Docker Engine API 服务器 |
| `attach` | 容器输入和输出的客户端：`attach`、`run -t`、`start -a` 和 API |
| `build_cache` | 按内容键保存的 `RUN` 结果、BuildKit 的缓存键与记录、`--cache-to`/`--cache-from` 存储和清理 |
| `builder` | `docker build` 的选项、上下文和输出 |
| `caps` | 容器的 Linux capability |
| `cli` | 把 `docker run` 和 `create` 的选项翻译为 Compose 文件 |
| `compose` | 解析单服务的 Compose manifest |
| `containers` | 容器记录、名称和 id |
| `cred` | guest 的用户、组和权限检查 |
| `dockerfile` | Dockerfile 构建引擎 |
| `elf`、`elf_image` | ELF 头；`PT_LOAD` 段的映射 |
| `engine` | 容器命令（`stop`、`kill`、`logs` 等） |
| `exec` | 在同一进程内的 `execve` |
| `files`、`files/*` | 文件描述符表；cache、disk、etc、fifo、inotify、locks、meta、netlink、objects、ops、overlay、permissions、pipe、pty、scm_rights、sigio、socket、wait |
| `fsemu` | 带 `fs` 前缀指令的模拟 |
| `futex` | Futex 等待队列 |
| `health` | 健康检查、重启策略和 supervisor |
| `heap` | 加载器自身的内存，并留有 Windows 不再提供内存时使用的储备 |
| `hostfs` | 主机磁盘访问和文件代理 |
| `acl` | 让 guest 自己打开其卷的权限 |
| `image` | OCI 镜像的读取、构建和运行 |
| `images` | 基于存储的镜像命令 |
| `ipcns` | 共享的 IPC namespace |
| `json` | 最小化的 JSON 支持 |
| `layer` | 在容器进程结束后仍保留的可写层 |
| `limits` | 不依赖 cgroup 的资源限制 |
| `loader` | 加载顺序和 guest 环境 |
| `main` | 参数分发 |
| `mem` | 访问 guest 内存 |
| `mm` | guest 内存管理器 |
| `neighbors` | 用于截断的跨进程视图 |
| `netns` | 位于另一个容器网络 namespace 中的容器 |
| `oom` | 容器的 OOM killer |
| `pidns` | 共享的 PID namespace |
| `ports` | 端口映射和虚拟地址 |
| `process` | `fork`、`clone`、wait 和 exit |
| `procfs` | 虚拟的 `/proc` |
| `procs` | 容器进程树的辅助函数 |
| `ptrace`、`ptrace/*` | `ptrace`，以及谁可以查看另一个进程 |
| `top` | 以 `ps` 的形式显示容器的进程，用于 `top` |
| `project` | Compose 命令 |
| `ram`、`ram/*` | RAM 文件（common、cursor、holder、space） |
| `registry` | WinHTTP 的 pull、push、认证和搜索 |
| `regs` | CPU 上下文寄存器 |
| `requests` | `exec`、`cp` 和 `diff` 的控制通道 |
| `resolve` | Compose 项目加载 |
| `resources` | 卷、网络、system 命令和事件 |
| `rewrite` | 证明哪些是代码，并给 `syscall` 打补丁 |
| `sandbox` | Job Object 和 AppContainer |
| `salvage` | 加载器被强制结束的容器的可写层 |
| `scans` | 共享内存中的反汇编结果缓存 |
| `section` | NT section |
| `sha256` | 通过 BCrypt 实现的 SHA-256 |
| `shape` | 不同构建在内存中共享的数据的格式 |
| `signals`、`signals/*` | 信号、投递和时钟 |
| `sites` | 已重写位置的表 |
| `stack` | guest 初始栈 |
| `status` | 正在运行容器的注册表 |
| `store` | `ELFO_HOME` 存储 |
| `sys/*` | Syscall 表：`aio`、`fs`、`info`、`io`、`misc`、`network`、`proc`、`wait` |
| `sysv` | SysV IPC |
| `tar` | tar 的读取和写入 |
| `template` | 用于 `--format` 的 Go 模板子集 |
| `threads` | guest 线程 |
| `trace` | `LOADER_TRACE` 日志 |
| `tree` | 进程树表 |
| `tty` | 模拟终端（`-t`）和行规程 |
| `veh` | 向量化异常处理程序 |
| `yaml` | 基于 `saphyr` 的 YAML 值类型 |

其他文件夹：`docs\` 用于构建本站点；`examples\` 中有一个示例程序。

## 设计规则

- 在内部模拟 Windows 所缺少的功能（mmap、`/proc`、fork、信号）；让 RAM 控制模拟。
- 当 NTDLL（`Nt*` 调用，手动声明）的性能优于 Win32 层时，优先使用 NTDLL。
- 把 1:1 的操作直接交给 Windows。
- 每一步都以测试、一次 clippy 检查和一次提交收尾。

### 进程之间共享的内存

两个 Elfo 版本的容器可能同时运行。它们在共享内存中看到的内容在编译 Elfo 时检查（`src\shape.rs`）：

- 凡是放入命名节（named section）或容器内存的结构，都在其后用 `shared!(T { 字段 })` 声明，并加上决定格式的常量（`shared!(T { 字段 } SLOTS, GRAIN)`）。这会给结构一个编号 `SHAPE`，它随字段及其顺序、类型和位置而变化。遗漏字段将无法编译。模块保存在容器内存中的类型还要列入该模块的 `KEPT`。
- 创建和打开节都使用 `Name`。`Name::shaped` 把编号放入名称，因此结构不同的两个版本各有自己的节，无需手动增加版本号。只有当字段类型不变而含义改变时，才增加结构旁边的 `MEANING`。
- 协调机器上所有版本的表（文件锁、端口、地址）保持同一个名称：使用 `Name::fixed`，编号由 `fixed!(T = 0x…)` 写定。任何改动都会使编译失败；新格式需要自己的名称，以及与只认识旧格式的版本共存的规则。

## 提交与发布

提交信息遵循 [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/)（`类型(范围): 描述`；`!` 或 `BREAKING CHANGE:` 脚注表示不兼容变更），版本号遵循 [SemVer](https://semver.org/)。版本号以 `0` 开头时，Elfo 处于 alpha 阶段，发布会标记为预发布。

推送 `v*` 标签后，由 GitHub Actions（`.github/workflows/release.yml`）完成发布：在 Windows 上运行格式检查、clippy 和测试，用 `scripts/release.ps1` 构建，并发布 `elfo.exe`、zip、SHA-256 校验和，以及根据上一个标签以来的提交生成的说明。标签必须与 `Cargo.toml` 中的版本一致。

```powershell
# 1. 在 Cargo.toml 中设置版本号，然后:
cargo update --workspace
git commit -am "chore(release): v0.2.0"
git tag v0.2.0
git push origin main v0.2.0
```

每次推送到 `main` 时，GitHub Actions 也会运行整个测试套件（`.github/workflows/ci.yml`），运行在构建发布版本的那台 Windows 上；它只是参考信息，标签不会等待它。打标签之前，请先在你自己的机器上运行整个测试套件：构建失败的标签不会有发布版本，修复会放到下一个版本中。

手动运行该工作流（Actions → release → Run workflow）会执行除发布以外的所有步骤；`.\scripts\release.ps1` 可在本地 `target\dist` 生成同样的文件。

## 文档站点

`docs\build.py` 从 `docs\content\<lang>\NN-slug.md` 构建站点。它需要 `python -m pip install markdown`。每个页面以一个 front matter 块（`title`、`section`）开头，数字前缀决定顺序。
