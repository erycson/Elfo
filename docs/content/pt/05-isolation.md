---
title: Isolamento
section: Conceitos
---

# Isolamento

`loader run <image>` pode executar o convidado dentro de um AppContainer do Windows e de um Job Object. Esta página explica as camadas, o que os limites realmente fazem e onde a fronteira é fraca.

## As camadas

| Camada | Finalidade |
| --- | --- |
| AppContainer | Um token do Windows de baixo privilégio. O convidado não consegue abrir arquivos, pipes ou endpoints de rede que não tenham sido concedidos ao AppContainer. |
| Job Object | Limita a memória e o número de processos, e encerra todos os processos quando o Job é fechado. |
| Broker de arquivos | O processo pai abre caminhos do host em nome do convidado, mas apenas dentro das raízes de volume declaradas. |

### AppContainer

O perfil se chama `elfo.guest`. O acesso à rede depende da rede do contêiner:

| Rede | Capacidades do AppContainer |
| --- | --- |
| `bridge`, padrão, `host` | `internetClient`, `internetClientServer`, `privateNetworkClientServer` |
| `internal` | `privateNetworkClientServer` |
| `none` | nenhuma |

O filho em sandbox é executado a partir de uma cópia do executável do loader colocada na pasta do perfil do AppContainer (`elfo-<size>-<mtime hex>.exe`), porque o AppContainer precisa conseguir ler o executável. Cada execução também recebe uma pasta própria `exec-<pid>\tmp`, usada como `TEMP`, `TMP` e pasta de controle do filho.

### Job Object

O Job usa estes limites: `JOB_OBJECT_LIMIT_PROCESS_MEMORY`, `JOB_OBJECT_LIMIT_ACTIVE_PROCESS`, `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, `JOB_OBJECT_LIMIT_AFFINITY` (`cpuset`) e o controle de taxa de CPU (`cpus`, `cpu_shares`).

| Limite | Padrão | Substituição |
| --- | --- | --- |
| Memória | metade da RAM, por processo; um limite pedido vale para o contêiner inteiro | `ELFO_LIMIT_MEMORY` (bytes) |
| Processos | 256 | `ELFO_LIMIT_PROCESSES` |

`run <image>` os define a partir do manifesto (`mem_limit`, `pids_limit`, as chaves de CPU e `deploy.resources.limits`), e o `update` os altera com o contêiner rodando.

!!! note "O limite de memória vale para o contêiner inteiro"
    Um limite pedido (`-m`, `mem_limit`, `update`, `ELFO_LIMIT_MEMORY`) restringe a memória física de todos os processos do contêiner: o processo pai a observa e mata o maior processo com `SIGKILL`, como o OOM killer do Linux (`--oom-kill-disable` desliga isso). O limite de commit do próprio Job é por processo e fica 1 GiB acima. Sem um limite pedido, vale apenas o limite por processo do Job.

### Broker de arquivos

A imagem e o manifesto do Compose chegam ao filho por meio de seções de memória herdadas (`ELFO_PACKAGE`). O sistema de arquivos raiz do convidado fica na memória do loader, e o que um contêiner altera nele é salvo como camada gravável no registro dele, então `stop` e `start` o mantêm (veja [Contêineres](containers.md)). Volumes são a forma de manter dados após o `rm` ou de compartilhá-los.

Para volumes, o filho envia requisições por um canal de pipe (`ELFO_CHANNEL`). O pai verifica se o caminho é absoluto, não contém `..` e está dentro de uma raiz declarada; depois o abre e devolve o handle com `DuplicateHandle`. Para links, ele também verifica se o destino permanece dentro de uma raiz. Nenhuma ACL no host é alterada. As raízes do broker são as pastas do host dos volumes, incluindo os anônimos (em `ELFO_HOME\volumes`), e as pastas pai dos logs de cache. Cada processo convidado tem seu próprio canal; após um `fork`, um novo é solicitado.

## Limites de recursos e quem os aplica

| Configuração | Efeito |
| --- | --- |
| `mem_limit`, `deploy.resources.limits.memory`, `-m` | Limite do contêiner inteiro: acima dele, o maior processo é morto com `SIGKILL`. `memswap_limit` o substitui pelo total de RAM mais swap; `-1` o remove |
| `pids_limit`, `deploy.resources.limits.pids`, `--pids-limit` | Limite do Job para processos ativos |
| `cpus`, `cpu_quota`/`cpu_period`, `cpu_percent`, `deploy.resources.limits.cpus` | Teto rígido de CPU no Job |
| `cpu_shares` | Peso de CPU no Job |
| `cpuset`, `cpu_count` | Afinidade de CPU no Job |
| `ulimits`, `shm_size`, taxas de `blkio_config` | Aplicados pelo loader: arquivos abertos, tamanho de arquivo, processos, tamanho de `/dev/shm`, taxa de E/S |
| Pesos de `blkio_config`, `mem_swappiness`, `mem_reservation`, `cpu_rt_*`, `cpuset_mems` | Validados como no Docker e visíveis ao convidado; o Windows não impõe nada |
| `oom_kill_disable`, `oom_score_adj` | `oom_kill_disable` desliga o OOM killer; `oom_score_adj` aparece em `/proc`, mas não muda qual processo é morto |
| `privileged`, `cap_add`, `cap_drop`, `security_opt`, `group_add`, `sysctls` | Simulados pelo loader (veja [Contêineres](containers.md)); nunca afrouxam o AppContainer |
| `pid`, `ipc` | `pid: host` e `container:x` compartilham o namespace de PIDs (`/proc`, sinais); `ipc: shareable`, `host` e `container:x` compartilham IPC SysV, filas POSIX e `/dev/shm` |

## Modos de ELFO_SANDBOX

| Valor | Comportamento |
| --- | --- |
| não definido (ou qualquer valor diferente de `0` e `1`) | Para `run <image>`: AppContainer mais Job Object. Um `loader <program>` standalone não fica em sandbox. |
| `1` | Apenas Job Object, sem AppContainer. Para um programa standalone, o loader se reinicia como filho dentro do Job. |
| `0` | Nenhum isolamento. Para depuração. |

O processo filho é marcado com a variável interna `ELFO_SANDBOX_CHILD=1`.

Os passos `RUN` do Dockerfile executam `loader run` com `ELFO_SANDBOX=0`. Os builds do Docker rodam como root, e o build precisa gravar em seu sistema de arquivos.

## Fronteira de segurança

Seja realista quanto ao que isso protege.

- O AppContainer e o broker restringem o que o convidado consegue alcançar no host: arquivos fora dos volumes e acesso à rede conforme a rede do contêiner.
- O convidado e o loader compartilham um único processo Windows. O convidado pode executar código nativo arbitrário, portanto ele só é tão contido quanto o token do AppContainer que o envolve. Não há fronteira de máquina virtual.
- Vulnerabilidades do kernel do Windows, ou fraquezas do próprio AppContainer, estão fora do controle do Elfo.
- O limite de memória é aplicado pelo loader, que verifica a memória física a cada 10 a 50 ms, e não pelo kernel. Os limites aplicados no próprio processo do convidado (ulimits, taxa de E/S) não são uma barreira contra código hostil.
- Não trate o Elfo como uma sandbox para código hostil do modo como uma VM seria. Use-o para código que você executaria em um contêiner normal e mantenha `ELFO_SANDBOX` no padrão para `run`.
- `exec` funciona apenas em contêineres em execução. `cp`, `diff`, `export` e `commit` funcionam também em contêineres parados: a camada gravável fica salva no registro do contêiner e o `start` a devolve.
