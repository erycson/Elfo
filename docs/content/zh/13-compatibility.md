---
title: Docker 兼容性
section: 参考
---

# Docker 兼容性

Elfo 遵循 Docker 的行为。本页列出已经一致的部分,以及因 Windows 没有对应机制而仍有差异的部分。

## 与 Docker 行为一致

- 前台 `run` 是容器的客户端，并写入容器日志。`attach`、`start -ai` 和分离键（`ctrl-p,ctrl-q`）可用，客户端消失后容器继续运行。
- `--network container:x` 和 `--pid container:x`，以及失败的 `run` 的退出状态 125、126 和 127。
- 对 root 以外的用户，以及没有 `CAP_DAC_OVERRIDE` 的 root，会检查文件权限。
- `pull` 输出与 Docker 相同,并保存 registry digest(`RepoDigests`)。
- 匿名卷是真正的卷:出现在 `volume ls` 中,`rm` 后保留,`rm -v` 或 `--rm` 时删除。
- CPU 限制(`--cpus`、`--cpu-period/--cpu-quota`、`--cpu-shares`、`--cpuset-cpus`,以及 Compose 的 `cpus`、`cpu_percent`、`cpu_shares`、`cpuset`)通过 Job Object 生效。
- `run`（带选项）和 `create` 会拉取缺失的镜像，`logs --since/--until` 按写入时间过滤，`update` 也适用于 Compose 创建的容器。
- 伪终端（`/dev/ptmx`）、容器之间的 `pid` 和 `ipc` 共享，以及在 `stop` 之后保留的可写层。

## 同样与 Docker 一致

- 构建缓存与 BuildKit 的相同（registry、local、inline、S3、Azure Blob、GitHub Actions）。只存在于本机的基础镜像没有 registry digest，因此与 Docker 一样，基于它的步骤只能在存在同一镜像的地方复用。
- `-P` 发布镜像暴露的端口，UDP 端口和 `host_ip` 也会生效。
- 内存、CPU、pids、ulimits、共享内存和 I/O 速率限制都会生效，`update` 可以在容器运行时修改它们。内存限制是整个容器的 cgroup，由 Windows 内核维持，带有 swap（`--memory-swap`）、OOM killer 和 `--oom-kill-disable`。`mem_reservation` 和 `mem_swappiness` 分别作为工作集下限和内存优先级生效，块 I/O 权重是容器之间的比例（见[隔离](isolation.md)）。
- capability、组、sysctl、`init`、固定 IP 与 MAC、namespace 模式、设备和 `--sig-proxy`:见[容器](containers.md)。
- `--ansi`、`--compatibility`、`--all-resources`、`--parallel` 和 `config --no-*` 标志按[容器](containers.md)中的说明工作。
- GPU 设备预留(`deploy.resources.reservations.devices`、`gpus`)会把显卡交给容器(见[显卡](containers.md#显卡))；`credential_spec` 会被拒绝，与 Docker 运行 Linux 容器时相同。bind 的 `propagation`、`selinux` 和 `recursive` 不改变任何东西，与没有 SELinux 和子挂载的主机一样。

## 仍有差异

- `macvlan` 和 `ipvlan` 网络无法到达物理网络：独立的 MAC 或在网卡上增加地址需要驱动程序或管理员权限。Docker Desktop for Windows 同样不支持 `macvlan`。
- Windows 程序无法访问 SCTP 端口：Windows 没有 SCTP。
- 使用 Kerberos 的 NFS：凭据是 `ELFO_HOME` 中的文件（`krb5.keytab` 和 `krb5cc_<uid>`）；没有 `rpc.gssd`，因此不会查找主机的内核密钥环或目录形式的缓存集合，PKINIT 身份中的智能卡（`PKCS11:`）不被读取，因为容器没有读卡器。不请求 FAST 保护（`rpc.gssd` 同样不请求）；通过 `kinit -T` 取得的票据可从缓存中使用。
- 通过 `SCM_RIGHTS` 传给另一个容器的 NFS 卷文件或声音设备，由发送方容器代为处理：发送方结束后，对它的操作会以 `EIO` 失败。接收到的混音器或 MIDI 描述符要求接收方容器本身拥有声音设备。
- [CDI hook](08-containers.md#cdi-hook)：Linux hook 在容器内而不是宿主机上运行，Windows hook 操作 rootfs 的副本，`poststop` 看到的也是副本。
- 基于 `libcudart` 的 CUDA 程序（包括 PyTorch）需要 glibc 镜像和安装了 WSL 的宿主机。
- 当父进程已经使用过显卡时，`fork` 之后执行的程序无法通过 Vulkan 和 OpenGL 使用显卡（OpenGL 改在 CPU 上运行）：Windows 驱动无法在复制后存活。没有 glibc 的镜像或没有 WSL 的宿主机上的 CUDA 也是如此。
- `ptrace` 可以附加、停止和释放线程（`PTRACE_TRACEME`、`ATTACH`、`SEIZE`、`INTERRUPT`、`LISTEN`、`CONT`、`DETACH`、`KILL`），并向跟踪者报告它们的信号；可以读写已停止线程的寄存器（包括扩展寄存器）和内存，看到的代码与程序自身的一致。它会在每个系统调用的开始和结束处停止，并允许跟踪者修改它们（`SYSCALL`、`SYSEMU`、`GET_SYSCALL_INFO`）。单步执行、断点和调试寄存器（硬件断点和观察点）也可用。`SETOPTIONS` 的事件也可用，新线程和子进程从诞生起即被跟踪（`strace -f`）。没有 `PTRACE_O_TRACESECCOMP`、`PTRACE_SINGLEBLOCK`，`exit_group` 时其他线程不会停止，`vfork` 的子进程也不会阻塞父进程。`process_vm_readv` 和 `/proc/<pid>` 可用，权限与 Linux 相同。
