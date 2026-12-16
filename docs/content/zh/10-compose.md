---
title: Compose
section: 指南
---

# Compose

`elfo compose` 实现了 Docker Compose 命令行和 Compose 文件格式。本页介绍 Elfo 如何读取文件、如何命名资源，以及它增加或拒绝了什么。

## 用法

```powershell
elfo compose [-f FILE]... [-p NAME] [--env-file F] [--profile P] [--project-directory D] [--dry-run] COMMAND
```

`elfo compose --help` 列出各个命令，`elfo compose COMMAND --help` 列出每个命令的选项。

命令：`up`、`down`、`ps`、`logs`、`exec`、`run`、`config`、`ls`、`start`、`stop`、`restart`、`kill`、`rm`、`pause`、`unpause`、`top`、`port`、`events`、`images`、`cp`、`create`、`wait`、`version`、`build`、`pull`、`push`、`scale`、`watch`、`attach`、`commit`、`export`、`stats`、`volumes`。

带值的全局标志：`-f/--file`、`-p/--project-name`、`--env-file`、`--profile`、`--project-directory`、`--ansi`、`--progress`、`--parallel`。开关：`--dry-run`、`--compatibility`、`--all-resources`、`--verbose`、`--no-ansi`。`--ansi` 为 `up` 和 `logs` 的服务前缀着色，`--compatibility` 用 `_` 命名容器，`--parallel` 限制同时拉取的镜像数量，`--all-resources` 包含未使用的网络和卷（见[容器](containers.md)）。未知标志会以 `unknown flag: X` 失败。

## 查找文件

没有 `-f` 时，Elfo 会在当前文件夹及其父文件夹中搜索 `compose.yaml`、`compose.yml`、`docker-compose.yaml` 或 `docker-compose.yml`，以及覆盖文件（`compose.override.*` 或 `docker-compose.override.*`）。

| 变量 | 含义 |
| --- | --- |
| `COMPOSE_FILE` | 文件列表。分隔符是 `COMPOSE_PATH_SEPARATOR`，默认为 `;`。 |
| `COMPOSE_ENV_FILES` | env 文件 |
| `COMPOSE_DISABLE_ENV_FILE` | `1` 或 `true` 会禁用默认的 `.env` |
| `COMPOSE_PROFILES` | 激活的 profile |
| `COMPOSE_PROJECT_NAME` | 项目名称 |

## 项目名称

优先级顺序为：`-p`、`COMPOSE_PROJECT_NAME`、顶层的 `name:`，然后是从文件夹派生出的名称（转为小写，保留 `a-z`、`0-9`、`-` 和 `_`，去掉开头的 `-` 或 `_`；如果什么都不剩则为 `elfo`）。有效的名称以小写字母或数字开头，并且只包含小写字母、数字、`-` 和 `_`。

资源的命名与 Docker 一致：容器为 `<project>-<service>-<n>`，网络为 `<project>_<name>`（默认为 `<project>_default`），卷为 `<project>_<name>`。会设置标准的 `com.docker.compose.*` 标签（`project`、`service`、`container-number`、`config-hash`、`oneoff`、`project.working_dir`、`project.config_files`、`version`、`depends_on`）。配置哈希发生变化的服务会被重新创建。

## Elfo 扩展键

| 键 | 位置 | 含义 |
| --- | --- | --- |
| `cache` | 长格式 bind 卷 | 回写缓存；参见[存储](storage.md) |
| `x-elfo-index`、`x-elfo-project` | 服务（内部） | 网络索引和项目，由 `run` 和 Compose 设置 |
| `x-elfo-gui` | 服务 | 为图形程序提供窗口；见[容器](containers.md) |
| `x-elfo-warnings` | 服务（内部） | 携带来自 `run` 的警告 |

其他 `x-*` 键会被忽略。

## 严格性

Elfo 不处理的键会被拒绝并报错，绝不会被静默忽略。顶层的 `version` 会被忽略。任何其他未知的顶层键都是错误。

Compose 规范中的大多数键与 Docker 行为一致，Windows 没有对应机制时由加载器模拟（见[隔离](isolation.md)和[容器](containers.md)）。仍然没有效果的键会打印警告（另见下面的其他规则）：

| 键 | 原因 |
| --- | --- |
| 远程 `logging.driver`（`syslog`、`fluentd` 等） | 改用 `json-file` |
| 服务网络的 `interface_name` | 接口始终是 `eth0` |
| `build.ssh`、`build.provenance`、`build.sbom` | 不转发 SSH agent，也不生成证明 |

其他规则：

- `init: true` 让程序作为 pid 2 运行在 `docker-init` 之下。
- `platform` 必须是 `linux/amd64` 或 `linux/x86_64`。
- 未知的 `logging.driver` 是错误。
- 服务网络的 `driver_opts` 没有效果。
- `working_dir` 必须是绝对路径。
- `pids_limit: -1` 表示不限制；否则必须是正整数。
- 与 Compose 一样，secrets 和 configs 的 `uid`、`gid`、`mode` 适用于由 `content` 或 `environment` 创建的项，不适用于 `file`。
- `deploy` 支持 `replicas`、`resources.limits`（内存、pids 和 cpus）以及 `restart_policy`。仅限 Swarm 的键会被忽略。
- 卷选项 `bind.propagation`、`bind.selinux` 和 `bind.recursive` 会被接受但不改变任何东西。设置 `volume.nocopy` 时，空卷不会得到镜像内容。`bind.create_host_path: false` 在路径不存在时会失败。
- `pull_policy` 接受 `always`、`never`、`missing`、`if_not_present`、`build`、`daily`、`weekly` 和 `every_*`。

## Provider 服务和模型

带 `provider` 的服务不运行容器：`up` 和 `create` 以 `compose --project-name=<名称> up --key=value <服务>` 调用 Docker 插件 `docker-<type>`（或 `PATH` 中的程序 `<type>`），`down` 调用它的 `down`。插件用 `setenv` 返回的变量以 `<服务>_<名称>` 传给依赖它的服务，`rawsetenv` 返回的变量保留原名。

顶层 `models` 使用 Docker Model Runner（`docker model` 插件）：模型会被拉取并配置（`context_size`、`runtime_flags`），每个列出它的服务得到 `<模型>_MODEL` 和 `<模型>_URL`（或 `model_var` 和 `endpoint_var`）。URL 是 `docker model status --json` 给出的地址；容器目前还无法访问在 Windows 主机上监听的程序，所以无法从容器内调用主机上的 runner。

## depends_on 和 hook

`depends_on` 支持 `service_started`、`service_healthy` 和 `service_completed_successfully`，以及 `required`。循环依赖以及未定义或已禁用的服务都是错误。支持 `post_start` 和 `pre_stop` hook。

## Profile

带有 `profiles` 的服务只有在某个 profile 被激活时才会运行：通过 `--profile`、`COMPOSE_PROFILES`，或在命令行上指定服务名称。

## develop.watch

`compose watch` 或 `up --watch`（`-w`）会监视每个服务的 `develop.watch` 中的路径，并应用规则的 action。

| 键 | 含义 |
| --- | --- |
| `action` | `sync`、`rebuild`、`restart`、`sync+restart` 或 `sync+exec` |
| `path` | 被监视的路径 |
| `target` | 容器中的绝对路径。`sync` 类 action 必填。 |
| `ignore`、`include` | 相对于被监视路径的 glob |
| `initial_sync` | 启动时同步一次 |
| `exec` | 命令，`sync+exec` 必填 |

监视器每 500 ms 轮询一次，比较修改时间和大小，并且不跟随符号链接。如果所选服务都没有 `develop.watch` 规则，`watch` 会以 "none of the selected services is configured for watch (develop.watch)" 失败。启动时它会打印 "watch enabled"。

## 会话示例

```powershell
elfo compose -f compose.yml -p proj up -d
elfo compose -f compose.yml -p proj ps
elfo compose -f compose.yml -p proj logs
elfo compose -f compose.yml -p proj down
```

此处未涵盖的与 Docker Compose 的差异，请参见[兼容性](compatibility.md)。
