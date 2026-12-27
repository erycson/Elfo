---
title: 工作原理
section: 概念
---

# 工作原理

本页描述 Elfo 从 `loader program` 到 guest 第一条指令之间做了什么，以及之后如何持续运行。

## 概览

```text
  Linux ELF file
       |
       v
  +-----------+   +-----------+   +----------+   +-------------+
  | mm / files|-->| ELF image |-->| rewrite  |-->| stack, VEH, |--> guest code
  | /proc     |   | (+ interp)|   | syscalls |   | entry       |    (native CPU)
  +-----------+   +-----------+   +----------+   +-------------+
                                                       |
        guest executes `syscall`  ---->  int3 / jmp stub
                                                       |
                                                       v
                                         vectored exception handler
                                                       |
                                                       v
                                      sys::* (syscall table) -> Windows
```

guest 与加载器运行在同一个 Windows 进程中。Linux 指针就是该进程中的真实指针，因此读取 guest 内存不需要拷贝。

## 加载顺序

`loader.rs` 按顺序执行以下步骤：

1. 启动内存管理器（`mm`）。
2. 启动文件层和 `/proc`。
3. 映射 ELF 镜像；如果文件带有 `PT_INTERP`，还要映射其解释器。`ld-musl` 之类的解释器从 guest 根目录读取。
4. 重写可执行代码。
5. 设置页面保护。
6. 安装向量化异常处理程序（VEH）。
7. 构建初始栈：`argc`、`argv`、`envp` 和辅助向量。
8. 跳转到入口点。

`ET_EXEC` 文件被映射到其固定地址。`ET_DYN` 文件（PIE 和动态链接器）被放置在内存 arena 中。

## Syscall 拦截

x86-64 Linux 程序通过 `syscall` 指令（字节 `0F 05`）调用内核。Windows 无法理解它。在 guest 运行之前，`rewrite.rs` 使用 `iced-x86` 对可执行代码进行反汇编，并替换每一条 `syscall`：

- 默认的替换是 `int3` 加一个 `nop`。断点会引发异常，由 VEH 处理该调用并在其后继续执行。
- 更快的路径：当一个至少 5 字节的窗口以 `syscall` 结尾时，它会被替换为 `jmp rel32`，跳转到一个直接调用翻译器的小型 stub（`sys::fast`）。只有当窗口内没有任何指令发生分支或使用 RIP 相对寻址，并且没有跳转目标落在窗口内部时，才会使用窗口。否则 Elfo 会回退到 `int3`。

与 Linux 一样，系统调用（包括 `fork`）除 `rax`、`rcx` 和 `r11` 之外不改变任何寄存器。Windows 代码可能改变部分 SIMD 寄存器，而克隆出的进程启动时不带其余寄存器，因此 stub 在调用期间把 `xmm`、`ymm`、`zmm` 和 `mxcsr` 保存在栈上（`simd.rs`）。

设置 `ELFO_NO_TRAMP`（任意值）会禁用跳转 stub，这在比较两条路径时很有用。

只有被证明是指令的字节才会被修改。可执行节中也存放着读起来像代码的常量（表、字符串），因此证明从文件声明为代码的位置（展开表、符号、入口点、Go 的函数表）出发，并沿着跳转、调用和 `switch` 表继续。对于没有展开表的文件（例如经过 `strip` 的静态程序），只要整个节都能读作指令，仅由数据中的指针指向的函数也算在内；链接器在两个节之间留下的字节不属于任何一个节。如果 `syscall` 之后紧跟着在信号打断后重新执行它的比较和回跳，那么即使没有任何代码通向它，也算作 `syscall`。如果一条指令的内部（常量、位移或跳转距离中）含有这两个字节，跳到它的中间就会执行它们，因此该指令会移到一个 stub 中，以不含这两个字节的方式完成同样的工作（`rewrite/carry.rs`）；每次执行约多花 1 ns，未发生的条件跳转则没有开销。其他任何 `0F 05`，无论是否在声明为代码的节中，都不会被改动：它所在的页以不可执行的方式映射，当程序真正执行到那里时，再从处理器所在的确切地址开始跟踪代码。如果由此证明该页中不再有待查找的 `syscall`，就开放该页；否则其中的代码从副本中运行，副本在该页取消映射时释放。这样的页在第一次进入时就会被开放，同时把所有线程的调试寄存器设为仍有疑问的 `0F 05`，因此它全速运行，只有其中一处即将执行时才停下。这样的寄存器共有四个：都被占用时，程序反复进入的页会从占用时间最长的页那里取得它们。必须在自己的页中单独运行的指令，会在其他线程停下时运行。如果机器上的其他东西（例如调试器）占用了这些寄存器，这些页会重新关闭，并保持关闭。跳转可达范围内没有空闲空间存放副本时也是如此。代码只重写一次，然后设为只读可执行（W^X）。以可执行权限映射的镜像内库文件，是镜像本身的写时复制视图：只有含 `syscall` 的页会被修补，其余页面由运行它的所有进程共享，并且在执行到之前不占用内存。修补后的页面也不必每个进程各复制一份：一旦有第二个进程映射同一段代码，这些页面就会放入一个 section，由容器内的所有进程映射。其他可执行代码则是私有拷贝。程序映射为可读写可执行的区域则按页处理。

从本地仓库镜像映射的代码，其反汇编结果会保存在镜像旁边（`<镜像>.scans3`），因此该镜像之后的容器不必再次反汇编同样的库（PostgreSQL 启动约省 0.16 秒，MySQL 约省 0.3 秒）。容器只报告它需要查看镜像的哪个位置：沙箱外的 loader 从镜像本身读取这些字节并写入该文件，因此一个容器无法改变另一个容器对其代码所做的处理。当镜像或 Elfo 中查找指令的部分发生变化时该文件会重新生成，`rmi` 会将其删除。

!!! note "限制"
    这里有两个假设：常量中不会恰好含有到文件中某个函数的准确距离；没有展开表、且代码从头到尾都能读作指令的库中不含常量。假设错误的代价是某个常量被改动，而绝不会是 Elfo 看不到的 `syscall`：每个可能执行的 `0F 05` 要么已被修补，要么已从所在指令中移出，要么位于不可执行的页中，要么由调试寄存器监视。在程序生成的代码（JIT）中，只改动程序实际到达的 `syscall`，因为程序可能会读取这些代码；其余的以同样方式监视。相应的测试是 `tests/jit.rs` 和 `tests/musl.rs` 中的 `constants_among_the_code_are_not_patched`。

### 线程局部存储

Linux 程序通过 `fs` 段访问线程局部数据。借助 FSGSBASE 指令（2012 年以来的 x86-64 处理器，Windows 10 及更高版本启用），每个 guest 线程直接把自己的基址装入 FS 寄存器，这些访问无需任何改动即可运行。Windows 在切换线程时会把该寄存器清零：下一次访问会出错（地址 0 附近没有任何映射），VEH 恢复基址并重新执行该指令。Windows 把这个异常写在当前使用的栈上，而 guest 的栈可能只有几 KB（Go 的 goroutine），因此凡是容得下一条跳转的访问，仍会被重写为从线程的 TEB 读取基址，这样不会出错。

基址保存在 TEB 的 ArbitraryUserPointer 字段中。如果没有这些指令，或设置了 `ELFO_NO_FSGSBASE`，则每次访问都必须使用它：`fs:[disp]`、`fs:[reg+disp]` 以同样的方式重写。当指令短于跳转所需的 5 字节时，其后的简单指令一并放入 stub。其余情况（中间有分支、栈指令）保持为 `int3`，由 VEH 模拟（`fsemu.rs`，整数 ALU 运算在 `alu.rs` 中）。

## 内存模型

`mm.rs` 把 guest 内存作为一个 NT 占位区（arena）来管理，并划分为 4 KB 页，分为两层：

- 区域（VMA）：guest 通过 `mmap`、`mprotect`、`brk` 等请求的内容。
- 视图（View）：实际的 Windows 映射，通过 `NtCreateSection`、`NtMapViewOfSection` 和 `NtUnmapViewOfSection` 创建（`section.rs`），NT 状态码被映射为 `errno`。

私有映射是写时复制的。增长的文件在访问触发 fault 时处理。缩小的文件在 syscall 之后处理。只要有任何进程持有某个文件的视图，NTFS 就不会截断该文件，因此 `neighbors.rs` 会让其他 Elfo 进程放弃它们的视图，待截断完成后再把视图恢复。

存放在 RAM 中的文件使用一种块结构，参见[存储](storage.md)。

容器不会把镜像复制到 RAM：镜像中的文件在被修改之前一直从映射的镜像中读取。大文件（64 KB 及以上）在解包后的 `<image>.flat` 中按页对齐，因此对未修改文件的私有 `mmap` 就是该文件的视图，页面按需读取。

### fault

非法访问（越过文件映射末尾、访问未映射范围或违反页面保护）会变成 `SIGBUS` 或 `SIGSEGV` 并投递给 guest 的处理程序，非法指令和除法错误会变成 `SIGILL` 和 `SIGFPE`。没有处理程序时进程终止，与 Linux 相同。

## 进程

- `fork`、`vfork` 和 `clone` 使用 `RtlCloneUserProcess`，即原生的 NT 进程克隆，它提供写时复制语义。子进程是一个新的 Windows 进程。同一容器的进程可以同时 `fork`。
- `execve` 在同一个 Windows 进程内替换程序（`exec.rs`）。
- 新程序同样要加载的映像会留在内存中：同一个程序，或同一个动态加载器。它的代码已经改写过，
  因此只需从文件恢复数据，对 busybox 小程序做 500 次 `fork` + `exec` 由 1.29 秒降为 0.95 秒。
  如果旧程序解除了映像的映射、在其上映射了别的内存，或把代码所在处改为可写，则重新加载
  （`loader.rs`）。
- 再次映射的库不会再次解码：修补后的代码及其桩以相对形式保存在容器内各进程共享的内存中，
  并写到新的映射上（`rewrite.rs`）。
- 父进程看到的退出码是 guest 的 `exit` 值与 `0xff` 按位与的结果。因信号而死亡会报告为 128 加信号编号。
- 一个位于共享 section 中的表（`tree.rs`）记录了整个进程树的父进程、进程组、会话、停止状态和待处理信号。
- 排队的信号受 `RLIMIT_SIGPENDING` 限制，其默认值为 `kernel.threads-max` 的一半，而后者像 Linux 那样由机器内存推算：超过限制后，对实时信号的 `sigqueue` 和 `tgkill` 返回 `EAGAIN`，`kill` 则投递信号但不带其携带的数据。POSIX 定时器不计入该限制。
- `sched_setaffinity`、`sched_setscheduler`、`sched_setattr`、`setpriority` 及其 `get` 形式可作用于容器中的任意进程，`setpriority` 还可按进程组和用户作用，结果和错误与 Linux 相同（`ESRCH`、按凭证返回 `EPERM`、超过 `RLIMIT_NICE` 返回 `EACCES`）。`sched_rr_get_interval` 在 `SCHED_RR` 下给出 100 ms，在 `SCHED_FIFO` 下给出 0，其余给出公平调度器的时间片。
- `SCHED_DEADLINE` 像 Linux 一样被接受和报告，拒绝条件也相同：runtime、deadline 和 period 不匹配时返回 `EINVAL`，没有 `CAP_SYS_NICE`（或线程不能在所有处理器上运行）时返回 `EPERM`，超过处理器的 95 % 或亲和性漏掉某个处理器时返回 `EBUSY`，未设置 `SCHED_FLAG_RESET_ON_FORK` 时 `fork` 和创建线程返回 `EAGAIN`。Windows 没有按截止时间的调度器：这样的线程与 `SCHED_FIFO`、`SCHED_RR` 线程一样，以时间关键线程优先级（15）运行。不预留也不强制运行时间，`SCHED_FLAG_DL_OVERRUN` 不发送 `SIGXCPU`，95 % 由每个容器单独计算。
- 必须在 `fork` 之后保留的共享状态（RAM 文件、SysV IPC、锁）存放在以相同地址继承的内存中。
- 子进程一旦不再持有父进程能察觉到的任何东西（描述符、锁、磁盘文件的视图），就通知父进程自己已结束，而不等待 Windows 拆除该进程。仍有其他线程在运行的子进程则由 Windows 报告。
- RAM 中的文件由一个专门为此创建的进程替整个容器持有，该进程没有线程，从不运行。其他进程只为自己打开的文件获取句柄，因此 `fork` 和进程退出的开销取决于打开了多少文件，而不是容器里有多少文件（见[存储](storage.md#ram-文件)）。
- 容器的第一个进程退出时，其余进程会被杀死，与 Linux 对 PID namespace 的处理一致。共享 PID namespace 的其他容器不受影响。

## 线程

每个 guest 线程都是一个 Windows 线程。它的 fs base 存放在其 TEB 中。一个 gate 会让 `fork` 等待，直到其他线程离开加载器，这样克隆就不会捕获到正处于加载器代码中间的线程。

Futex 等待队列存放在加载器的内存中（`futex.rs`）。跨越 `fork` 后每个进程有自己的队列：唤醒进程间共享 futex 的一方还会触发一个命名事件，因此另一个进程中的等待者会立即醒来；它也会不时重新检查该字，这在 Linux 中属于允许的虚假唤醒。`fcntl` 和 `flock` 锁以同样的方式唤醒等待者。

## 信号

`signals.rs` 及其子模块实现了处置方式、掩码、在 guest 栈上投递、`rt_sigreturn` 以及定时器（`alarm`、`setitimer`、`timer_create`）。投递时会在 guest 栈上构建信号帧，并把线程转向处理程序。发送给其他进程的信号使用进程树表。

## 文件、管道和套接字

1:1 的操作直接交给 Windows。管道使用 NT 管道。套接字使用 Winsock；`AF_UNIX` 数据报套接字通过 UDP loopback 承载，`SOCK_SEQPACKET` 是带长度前缀的流。在通过 `AF_UNIX` 流套接字发送描述符（`SCM_RIGHTS`）之前，其数据传输不使用任何共享锁。`poll`、`select` 和 `epoll` 通过 NTDLL 的 AFD poll（`afd.rs`）在套接字上睡眠，一有流量即被唤醒；Windows 没有可用来等待管道数据的对象，因此容器内任何写入、读取或关闭管道、FIFO、`eventfd` 或消息队列的一方都会触发一个命名事件，等待者就睡在该事件上（`bell.rs`）；无人等待时，触发只需一次内存读取。从容器外部写入的数据、控制台和文件仍定期检查。Linux 原生 AIO 在提交时执行每个请求。以 `O_SYNC` 或 `O_DSYNC` 打开的文件会直写（write-through）到磁盘。符号链接在可能时使用原生相对链接，否则使用 WSL 风格的重解析点。Unix 权限保存在一张虚拟表中，以 NTFS 文件 ID 为键，并由 `cred.rs` 执行用户和组检查。新建的名称从一开始就带有其属主和权限：如果某项检查在另一个进程仍在创建它时会拒绝访问，则重新检查一次。

其他被模拟的对象：FIFO、`fcntl` 和 `flock` 锁（位于共享的具名 section 中）、`inotify`、`SCM_RIGHTS`、`eventfd`、`timerfd`、`pidfd`、SysV 共享内存、信号量和队列、网络适配器的 `netlink` 视图，以及伪终端（`/dev/ptmx`、`/dev/pts/N`），行规程由加载器实现。 `-t` 的终端也是其中之一，其状态保存在容器的共享内存中；另一端是控制台，对 `exec -t` 则是文件。

与 Linux 一样，读写位置属于打开的文件：通过 `dup`、`fork` 或 `SCM_RIGHTS` 共享的描述符会从对方停下的地方继续，文件夹和 `/proc` 中的文件也是如此。root 以外的用户，以及没有 `CAP_DAC_OVERRIDE` 的 root，在任何指定文件名的调用中都需要对路径上每个文件夹拥有搜索权限（否则为 `EACCES`）。对 `SOCK_SEQPACKET` 套接字的每次读取都得到一条完整的消息，有多个读取者时也一样。

## /proc

`procfs.rs` 提供一个虚拟的 `/proc`：

- `/proc/self` 和 `/proc/<pid>`：`auxv`、`cgroup`、`cmdline`、`comm`、`cwd`、`environ`、`exe`、`fd/`、`fdinfo/`、`io`、`limits`、`maps`、`mem`、`mountinfo`、`mounts`、`ns/`、`oom_score`、`personality`、`root`、`smaps`、`smaps_rollup`、`stat`、`statm`、`status`、`task/`
- `/proc/meminfo`、`/proc/cpuinfo`、`/proc/uptime`、`/proc/version`
- 进程和每个线程的名称（`prctl(PR_SET_NAME)`、`pthread_setname_np`）显示在 `comm`、`Name` 和 `stat` 中，其他进程也能看到。同一进程的线程可以写彼此的 `task/<tid>/comm`；`execve` 使用新程序的名称
- `personality(2)` 按线程保存，并由其子进程和新程序继承；可在 `/proc/<pid>/personality` 中看到。设置 `ADDR_NO_RANDOMIZE`（调试器会这样做）后，下一次 `execve` 会让程序、堆、映射和栈在每次运行时都位于相同的地址；否则由 Windows 选择。`PER_LINUX32` 和 `UNAME26` 会改变 `uname` 的结果，`STICKY_TIMEOUTS` 和 `READ_IMPLIES_EXEC` 与 Linux 行为一致，其余标志仅被保存
- 在 `task/<tid>` 中，`Pid` 和 `stat` 的第 1 个字段是线程号，`Tgid` 是所属进程。非首线程的 `/proc/<tid>` 可以打开，但 `/proc` 不列出它
- 由 `exec` 启动的进程，其父进程在容器之外：`PPid` 和 `getppid()` 为 0，与 Docker 一致
- `status` 包含 `FDSize`（描述符表的容量）、`SigQ`（该用户排队的信号数 / `RLIMIT_SIGPENDING`）、`VmPin`（0：没有任何东西固定内存）、`VmLck`（`mlock`、`mlock2`、`MAP_LOCKED` 和 `mlockall` 锁定的内存，受 `RLIMIT_MEMLOCK` 限制，错误与 Linux 相同；它们不会让任何内容常驻 RAM）和 `VmPTE`（Linux 为已映射页面会使用的页表）。`Cpus_allowed` 中本机每四个处理器占一位数字，每 32 个处理器加一个逗号。`/proc/thread-self` 指向调用线程的目录
- `/proc/<pid>/root/...` 和 `/proc/<pid>/cwd/...` 通向这些目录下的文件，出现在路径中间时同样如此，对容器内的其他进程也有效
- 进程的 `mounts`、`limits`、`oom_score` 和 `oom_score_adj`，`/proc/sys`，以及 `/sys/class/net` 和 `/sys/fs/cgroup`
- `maps`、`smaps`、`fd`、`fdinfo`、`io`、`stat`、`statm`、`status`、`auxv` 和 `ns` 由进程本身回答，被信号停止或所在容器暂停时也是如此。`smaps` 和 `smaps_rollup` 逐页测量，`VmRSS` 是它们的总和，不含加载器的内存。被 Windows 移出工作集的页面仍是常驻的，但不算 `Referenced`；只存在于页面文件中时计入 `Swap`

部分 `stat` 字段会报告为零。

## Guest 环境

guest 看不到 Windows 环境。

容器中的进程得到 Docker 给出的环境：`PATH`（下表中的默认值）和 `HOSTNAME`，再叠加镜像和用户的变量（`-e`、`--env-file`、`environment`）；只有带终端（`-t`）时才有 `TERM=xterm`；`HOME` 未设置时取自进程所用用户在 `/etc/passwd` 中的条目（没有条目则为 `/`）。`exec` 使用容器的变量，`HOME` 按它自己的用户，`TERM` 按它自己的终端；健康检查没有终端。构建中的 `RUN` 没有 `HOSTNAME`。

对于直接运行的程序（`elfo ./prog`），加载器会移除所有 `ELFO_*` 变量、`LOADER_TRACE`、`PROCESSOR_*`、一份仅限 Windows 的变量列表，以及任何值为 Windows 路径的变量。然后在缺失时填入默认值：

| 变量 | 默认值 |
| --- | --- |
| `PATH` | `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin` |
| `HOME` | `/root` |
| `USER` | `root` |
| `LOGNAME` | `root` |
| `SHELL` | `/bin/sh` |
| `TERM` | `xterm-256color` |

## 跟踪

设置 `LOADER_TRACE` 后，加载器内部会向 stderr 打印 `[trace]` 行。每个进程结束时会报告它到达不可执行映射页面的次数：多次到达同一页面会使程序变慢。`LOADER_TRACE=calls` 不打印跟踪内容：每个进程结束时会在 `[calls]` 行中报告每个系统调用的次数和耗时，以及它向沙箱外的加载器发出的请求。
