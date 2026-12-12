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

O Job usa estes limites: `JOB_OBJECT_LIMIT_PROCESS_MEMORY`, `JOB_OBJECT_LIMIT_ACTIVE_PROCESS` e `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.

| Limite | Padrão | Substituição |
| --- | --- | --- |
| Memória | 2 GiB | `ELFO_LIMIT_MEMORY` (bytes) |
| Processos | 256 | `ELFO_LIMIT_PROCESSES` |

`run <image>` define ambos a partir do manifesto: `mem_limit`, `pids_limit` e `deploy.resources.limits`.

!!! note "O limite de memória é por processo"
    `JOB_OBJECT_LIMIT_PROCESS_MEMORY` limita cada processo, não o Job inteiro. Um contêiner com muitos processos pode usar, no total, mais que o limite. O Elfo não tem um teto de memória para o Job como um todo.

### Broker de arquivos

A imagem e o manifesto do Compose chegam ao filho por meio de seções de memória herdadas (`ELFO_PACKAGE`). O sistema de arquivos raiz do convidado fica na memória do loader, então as gravações nele desaparecem quando o contêiner termina. Para persistir é preciso um volume.

Para volumes, o filho envia requisições por um canal de pipe (`ELFO_CHANNEL`). O pai verifica se o caminho é absoluto, não contém `..` e está dentro de uma raiz declarada; depois o abre e devolve o handle com `DuplicateHandle`. Para links, ele também verifica se o destino permanece dentro de uma raiz. Nenhuma ACL no host é alterada. As raízes do broker são as pastas do host dos volumes, os volumes anônimos em `containers\<name>\anon` e as pastas pai dos logs de cache. Cada processo convidado tem seu próprio canal; após um `fork`, um novo é solicitado.

## Limites de recursos: reais e aceitos

| Configuração | Efeito |
| --- | --- |
| `mem_limit`, `deploy.resources.limits.memory`, `-m` | Real (limite do Job por processo) |
| `pids_limit`, `deploy.resources.limits.pids`, `--pids-limit` | Real (limite de processos ativos) |
| `cpus`, `cpu_shares`, `cpu_quota`, `cpuset`, `blkio_config`, `memswap_limit`, `ulimits`, `shm_size` e similares | Aceitos com um aviso, sem efeito |
| `privileged`, `cap_add`, `cap_drop`, `security_opt`, `sysctls` | Aceitos com um aviso, sem efeito: o AppContainer é a fronteira |
| `ipc`, `pid`, `uts`, `devices`, `gpus`, `runtime` e similares | Aceitos com um aviso, sem efeito: não há namespaces nem dispositivos |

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
- O limite de memória é por processo. Os limites de CPU, E/S de disco e swap não são aplicados.
- Não trate o Elfo como uma sandbox para código hostil do modo como uma VM seria. Use-o para código que você executaria em um contêiner normal e mantenha `ELFO_SANDBOX` no padrão para `run`.
- `exec` funciona apenas em contêineres em execução. `cp`, `diff`, `export` e `commit` funcionam também em contêineres parados: a camada gravável fica salva no registro do contêiner e o `start` a devolve.
