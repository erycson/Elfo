---
title: Isolamento
section: Conceitos
---

# Isolamento

`elfo run <image>` pode executar o convidado dentro de um AppContainer do Windows e de um Job Object. Esta página explica as camadas, o que os limites realmente fazem e onde a fronteira é fraca.

## As camadas

| Camada | Finalidade |
| --- | --- |
| AppContainer | Um token do Windows de baixo privilégio. O convidado não consegue abrir arquivos, pipes ou endpoints de rede que não tenham sido concedidos ao AppContainer. |
| Job Object | Limita a memória e o número de processos, e encerra todos os processos quando o Job é fechado. |
| Permissões dos volumes | Cada pasta de volume é liberada para uma capability que só os contêineres que a montam possuem. Um broker no processo pai cobre o que as permissões não conseguem. |

### AppContainer

Um contêiner roda num **AppContainer menos privilegiado** (LPAC): ele não recebe nem o que o Windows libera para todo pacote de aplicativo (arquivos, chaves de registro e objetos concedidos a `ALL APPLICATION PACKAGES`), só o que as próprias capabilities nomeiam. Ele também tem `registryRead`, que o Windows exige para abrir sockets num LPAC.

`--isolation compat` (Compose: `isolation: compat`) roda o contêiner num AppContainer comum, para um caso em que o mais restrito atrapalhe. Contêineres com `--network none` sempre rodam assim: o Windows não abre socket nenhum, nem loopback, num LPAC sem capability de rede.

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
    Um limite pedido (`-m`, `mem_limit`, `update`, `ELFO_LIMIT_MEMORY`) é um cgroup sobre todos os processos do contêiner. O kernel do Windows mantém a memória física deles abaixo dele com limites rígidos de working set, então ele nunca é ultrapassado; o que não cabe vai para o arquivo de paginação, até o swap de `--memory-swap` (o mesmo tanto do limite se você não disser outra coisa, `-1` sem teto). Passando de memória mais swap, o OOM killer mata o processo de maior badness, calculado como no Linux (a memória que ele tocou, residente ou no swap, com a compartilhada, mais as tabelas de páginas, ajustado por `oom_score_adj`), que sai com 137, marca `OOMKilled` e emite o evento `oom`; com `--oom-kill-disable` ele é suspenso até que `update` dê mais memória. Memória que um programa mapeia e não toca (pilhas de threads, arenas de um alocador) não conta, como no Linux: o limite de commit por processo do Job nunca fica abaixo do padrão de metade da RAM. Também não contam os arquivos que o contêiner grava na própria raiz, mesmo mapeados: eles fazem o papel de arquivos em disco, cujas páginas o Linux descarta em vez de matar alguém por elas. O que está em um `tmpfs` ou em `/dev/shm` conta, como no Linux. Sem um limite pedido, vale apenas ele.

### Volumes e o broker de arquivos

A imagem e o manifesto do Compose chegam ao filho por meio de seções de memória herdadas (`ELFO_PACKAGE`). O sistema de arquivos raiz do convidado fica na memória do loader, e o que um contêiner altera nele é salvo como camada gravável no registro dele, então `stop` e `start` o mantêm (veja [Contêineres](containers.md)). Volumes são a forma de manter dados após o `rm` ou de compartilhá-los.

O convidado abre os arquivos dos seus volumes por conta própria, na velocidade de um programa nativo do Windows. Para isso, antes de o contêiner iniciar, o Elfo acrescenta uma entrada herdável às permissões de cada pasta de volume, para uma capability de AppContainer derivada daquela pasta (`rw` e `ro` têm capabilities diferentes), e coloca no token do contêiner apenas as capabilities dos volumes que ele monta. Assim um contêiner não alcança os volumes de outro, e um volume `:ro` é somente leitura também para o Windows. As entradas ficam na pasta; elas não liberam mais nada, e `icacls <pasta> /remove:g *<SID>` remove uma delas. A primeira montagem de uma pasta grande demora mais, porque o Windows repassa a entrada a tudo o que há nela (cerca de 5 segundos por 100.000 arquivos, uma única vez).

Um arquivo ou pasta **movido** para dentro de um volume mantém as permissões que tinha antes. Quando o Windows recusa o acesso ao convidado, o pedido vai para um broker no processo pai por um canal de pipe (`ELFO_CHANNEL`): ele verifica se o caminho é absoluto, não contém `..` e está dentro de um volume declarado, acrescenta a entrada que falta (nunca através de um link que sai do volume) e responde. O acesso seguinte é direto. O broker também atende volumes inteiros onde não dá para acrescentar a entrada: sistemas de arquivos sem permissões (FAT, exFAT, alguns compartilhamentos de rede), pastas cujas permissões o seu usuário não pode alterar e unidades inteiras, que ficam intocadas. Cada processo convidado tem seu próprio canal; após um `fork`, um novo é solicitado. No AppContainer padrão (menos privilegiado) o Windows também recusa os controles que leem e criam links e abrem buracos em arquivos; o broker faz isso pelo contêiner, então um link num volume custa uma mensagem a ele.

## Limites de recursos e quem os aplica

| Configuração | Efeito |
| --- | --- |
| `mem_limit`, `deploy.resources.limits.memory`, `-m`, `memswap_limit` | Cgroup de memória do contêiner inteiro: limite físico rígido, swap até `memswap_limit` menos o limite, depois o OOM killer |
| `pids_limit`, `deploy.resources.limits.pids`, `--pids-limit` | Tarefas (processos e threads), como o cgroup pids do Linux: `fork` e `pthread_create` recebem `EAGAIN` (`/sys/fs/cgroup/pids.*`). O Job também limita os processos ativos |
| `cpus`, `cpu_quota`/`cpu_period`, `cpu_percent`, `deploy.resources.limits.cpus` | Teto rígido de CPU no Job. Sem `cpuset`, os processos também ficam num grupo pequeno de processadores de desempenho (CPU Sets; o `nproc` continua mostrando os outros), para que os despertares não atravessem a máquina toda |
| `cpu_shares` | Peso de CPU no Job |
| `cpuset`, `cpu_count` | Afinidade de CPU no Job. Os processadores lógicos 0 e 1 são do Windows: um contêiner nunca roda neles (e uma afinidade que os cita os perde), nem os conta: `nproc`, `/proc/cpuinfo`, `/proc/stat`, `/sys/devices/system/cpu/online` e `cpuset.cpus.effective` dão os processadores em que ele pode rodar, com os números reais, como no Docker com um cpuset. Uma máquina com menos de quatro mantém todos |
| `ulimits`, `shm_size`, taxas de `blkio_config` | Aplicados pelo loader: arquivos abertos, tamanho de arquivo, processos, tamanho de `/dev/shm`, taxa de E/S |
| `mem_reservation`, `mem_swappiness` | A reserva é um mínimo rígido de working set; o swappiness define a prioridade de memória das páginas |
| Peso e peso por dispositivo de `blkio_config`, `--blkio-weight`, `--blkio-weight-device` | Contêineres que fazem E/S de disco ao mesmo tempo o dividem na proporção dos pesos (100 sem peso), escalonados pelo loader. Eles enxergam um único disco, então a entrada por dispositivo dele substitui o peso |
| `cpuset_mems` | A memória anônima é alocada nesses nós NUMA; um nó que a máquina não tem é recusado |
| `cpu_rt_*` | Descartados com um aviso, como o Docker faz num host com cgroup v2 |
| `oom_kill_disable`, `oom_score_adj` | `oom_kill_disable` suspende em vez de matar; `oom_score_adj` aparece em `/proc` e pesa na escolha do processo a matar (-1000 nunca é escolhido) |
| `privileged`, `cap_add`, `cap_drop`, `security_opt`, `group_add`, `sysctls` | Simulados pelo loader (veja [Contêineres](containers.md)); nunca afrouxam o AppContainer |
| `pid`, `ipc` | `pid: host` e `container:x` compartilham o namespace de PIDs (`/proc`, sinais). Com `container:x`, os órfãos vão para o primeiro processo de `x`, que espera por eles, e o fim dele encerra os outros; `ipc: shareable`, `host` e `container:x` compartilham IPC SysV, filas POSIX e `/dev/shm` |

## Modos de ELFO_SANDBOX

| Valor | Comportamento |
| --- | --- |
| não definido (ou qualquer valor diferente de `0` e `1`) | Para `run <image>`: AppContainer mais Job Object. Um `loader <program>` standalone não fica em sandbox. |
| `1` | Apenas Job Object, sem AppContainer. Para um programa standalone, o loader se reinicia como filho dentro do Job. |
| `0` | Nenhum isolamento. Para depuração. |

O processo filho é marcado com a variável interna `ELFO_SANDBOX_CHILD=1`.

Os passos `RUN` do Dockerfile executam `elfo run` com `ELFO_SANDBOX=0`. Os builds do Docker rodam como root, e o build precisa gravar em seu sistema de arquivos.

## Fronteira de segurança

Seja realista quanto ao que isso protege.

- O AppContainer, as permissões dos volumes e o broker restringem o que o convidado consegue alcançar no host: arquivos fora dos volumes e acesso à rede conforme a rede do contêiner.
- O convidado e o loader compartilham um único processo Windows. O convidado pode executar código nativo arbitrário, portanto ele só é tão contido quanto o token do AppContainer que o envolve. Não há fronteira de máquina virtual. Reescrever cada `syscall` faz os programas Linux funcionarem, e não é uma barreira: um convidado hostil pode achar as funções do Windows na própria memória e chamá-las.
- Vulnerabilidades do kernel do Windows, ou fraquezas do próprio AppContainer, estão fora do controle do Elfo.
- A memória física é limitada pelo kernel do Windows; a soma com o swap é medida pelo loader, então a soma pode passar do limite por um instante antes de o OOM killer agir. Ele olha a cada 1 a 4 ms enquanto o uso de memória muda e chega a olhar só a cada 40 ms enquanto nada se mexe; um processo também o acorda, e espera por ele, ao terminar, no `execve`, ao liberar um intervalo grande ou depois que muitos dados são gravados na sua memória. Quando o próprio Windows recusa memória que um programa tinha mapeado, a página é pedida de novo depois que o OOM killer abre espaço: ele encerra o processo que chegou ao que um só pode reservar ou, com a máquina sem memória, o de maior badness. `memory.current`, `memory.peak` e `memory.swap.current` contam uma vez cada página que os programas tocaram, residente ou não, também com swap ilimitado (`--memory-swap -1`) e de um processo encerrado por um sinal. Do loader, elas têm os dados dele em cada processo (2 a 7 MB em um contêiner pequeno), como o Linux cobra o que o kernel guarda para um processo; o código dele e as bibliotecas do Windows, que estão na memória uma só vez para todos os contêineres, não são cobrados. Três coisas ficam de fora, porque o Windows não as informa. Uma página de memória anônima compartilhada que só teve zeros é descartada pelo Windows quando ele a tira da memória, então não conta até ser tocada de novo (4 KB cada; um programa que enche de zeros uma memória compartilhada bem maior que o limite parece usar pouco mais que o limite). A memória que um processo toca e devolve entre duas olhadas, em pedaços menores que 1 MB, pode faltar no pico, em menos de 1 MB por pedaço. E o que outros processos gravaram em arquivos de `tmpfs` ou `/dev/shm` é informado em passos de 4 MB, então o swap pode estar atrasado em até 4 MB por processo que grava. Um arquivo esparso ali conta 32 KB para cada lugar gravado (1/64 do passo de `ELFO_GROWS`), onde o Linux conta 4. Os limites aplicados no próprio processo do convidado (ulimits, taxa de E/S) não são uma barreira contra código hostil.
- Um limite que o Elfo não definiu, de um Job do Windows em volta dele (um serviço, um agente de build, um terminal com teto) ou de uma máquina sem memória, vale como um cgroup pai no Linux: aplica-se o mais apertado. `free`, `/proc/meminfo` e `memory.max` mostram o limite do contêiner, e não o que está em volta, também como no Linux. A memória que o Windows recusa ainda é prometida por um `mmap` com escrita, por menor que seja, e quando ela é tocada o OOM killer abre espaço, como no Linux; ela é `ENOMEM` para `brk` (o `malloc` então pede ao `mmap`) e para código, e `EAGAIN` para uma thread nova. As pilhas das threads tiram desse limite o que tocam, e não o seu tamanho inteiro. O Elfo difere do Linux em um caso: com menos de um oitavo desse limite livre, uma função cujo quadro tem uns 64 KB ou mais, compilada sem sondagem de pilha (`-fstack-clash-protection`), pode encerrar o programa com `SIGSEGV` se a thread dela nunca desceu tanto, porque o Windows não tem onde avisar da falha.
- Não trate o Elfo como uma sandbox para código hostil do modo como uma VM seria. Use-o para código que você executaria em um contêiner normal e mantenha `ELFO_SANDBOX` no padrão para `run`.
- `exec` funciona apenas em contêineres em execução. `cp`, `diff`, `export` e `commit` funcionam também em contêineres parados: a camada gravável fica salva no registro do contêiner e o `start` a devolve.
