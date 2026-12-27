---
title: Configuração
section: Referência
---

# Configuração

## Variáveis de ambiente

### Variáveis que você pode definir

| Variável | Significado | Padrão |
| --- | --- | --- |
| `ELFO_HOME` | Pasta para imagens, volumes, contêineres, eventos e credenciais | `%USERPROFILE%\.elfo` |
| `ELFO_ROOT` | Raiz do convidado no modo standalone | A pasta do programa |
| `ELFO_TMPFS` | Prefixos de caminho do convidado, separados por vírgula, mantidos na RAM. `/` significa tudo. | Não definido: tudo em disco |
| `ELFO_GROWS` | Tamanho do segmento de arquivo em RAM: `kb:N`, `mb:N` ou `gb:N`, arredondado para cima até 64 KB | `mb:2` |
| `ELFO_SANDBOX` | `0` sem isolamento, `1` apenas Job Object; caso contrário, AppContainer mais Job para `run <image>` | Não definido |
| `ELFO_LIMIT_MEMORY` | Limite de memória do contêiner, em bytes (veja [Isolamento](isolation.md)) | metade da RAM, por processo |
| `ELFO_LIMIT_PROCESSES` | Máximo de processos ativos, para o Job Object | 256 |
| `ELFO_NO_TRAMP` | Se definida (qualquer valor), desativa os stubs de salto para `syscall` e acessos `fs:` | Não definido |
| `ELFO_NO_FSGSBASE` | Se definida (qualquer valor), emula os acessos `fs:` em vez de usar o registrador FS | Não definido |
| `ELFO_HUB` | URL base para `search` | `https://hub.docker.com` |
| `ELFO_CACHE_FRONTEND` | Frontend de Dockerfile de um build com `--cache-from`/`--cache-to`; `off` mantém o construtor e o formato de cache do Elfo | `docker/dockerfile:1.29.0` |
| `LOADER_TRACE` | Se definida, imprime linhas `[trace]` no stderr; `calls` imprime só a contagem e o tempo de cada chamada de sistema | Não definido |
| `ELFO_DUMP` | Na saída, grava o sistema de arquivos em RAM como um tar de camada no arquivo indicado. Usado pelo `RUN` do Dockerfile. | Não definido |
| `ELFO_KEEP_TEMP` | Se definida (qualquer valor), um início não mexe nos arquivos de camada que versões anteriores deixaram em `%TEMP%` | Não definido |
| `ELFO_API_TRACE` | Se definida, o `elfo api` imprime cada requisição do BuildKit no stderr | Não definido |
| `ELFO_GUI_TRACE` | Se definida, o servidor X11 do `--gui` imprime no stderr os erros X que devolve | Não definido |

Para `run <image>`, o manifesto (`mem_limit`, `pids_limit`, `deploy.resources.limits`) define as duas variáveis de limite. Veja [Isolamento](isolation.md).

### Variáveis do Compose

`COMPOSE_FILE`, `COMPOSE_PATH_SEPARATOR`, `COMPOSE_ENV_FILES`, `COMPOSE_DISABLE_ENV_FILE`, `COMPOSE_PROFILES`, `COMPOSE_PROJECT_NAME` e `COMPOSE_PARALLEL_LIMIT`. Veja [Compose](compose.md).

### Variáveis internas

O loader define estas para seus próprios processos filhos. Não as defina manualmente.

| Variável | Usada para |
| --- | --- |
| `ELFO_SANDBOX_CHILD` | Marca o filho em sandbox |
| `ELFO_CHANNEL` | Handles do pipe do broker (requisição, resposta, pasta) |
| `ELFO_PACKAGE` | Handles das seções de memória que carregam a imagem e o manifesto |
| `ELFO_NETWORK` | Tipo de rede: `bridge`, `none`, `internal`, `host` |
| `ELFO_CTL` | A pasta de controle do contêiner |
| `ELFO_ID` | Id de registro do contêiner em execução |
| `ELFO_NAME` | Nome do contêiner (também é a chave dos volumes anônimos) |
| `ELFO_SERVICE`, `ELFO_PROJECT` | Serviço e projeto do Compose |
| `ELFO_SUPERVISED` | Marca uma execução sob o supervisor de reinício |
| `ELFO_TEE_LOG` | Faz um `run` em primeiro plano copiar sua saída para o log do contêiner |
| `ELFO_ATTACH` | Pipe, número de clientes a esperar e tamanho da janela de um contêiner cuja saída é acompanhada desde o primeiro byte |
| `ELFO_LIMIT_CPU_RATE`, `ELFO_LIMIT_CPU_WEIGHT`, `ELFO_LIMIT_CPUSET`, `ELFO_CGROUP` | Limites de CPU e de memória vindos do manifesto |
| `ELFO_OOM_WAKE` | Handle do evento que acorda o OOM killer |
| `ELFO_TEE_ROTATE`, `ELFO_TEE_QUIET` | Rotação do log; saída só para o log (contêiner destacado) |
| `ELFO_PIDSLOT`, `ELFO_PIDNS`, `ELFO_IPCNS` | Número do processo e namespaces de PID e IPC compartilhados |
| `ELFO_HOSTNAME`, `ELFO_PORTS` | Hostname padrão; portas escolhidas pelo primeiro processo |
| `ELFO_TTY` | O contêiner tem um terminal simulado (`-t`) |

Todas as variáveis `ELFO_*` e `LOADER_TRACE` são removidas do ambiente do convidado.

## Estrutura de ELFO_HOME

Veja [Armazenamento](storage.md#estrutura-de-elfo_home) para a tabela de arquivos e pastas.

## Códigos de saída

| Código | Significado |
| --- | --- |
| 0 a 255 | O status de saída do convidado (`exit & 0xff`) |
| 128 + n | O convidado morreu pelo sinal `n` |
| 137 | Um contêiner cujo processo desapareceu sem reportar ou cujo loader foi encerrado de fora, um morto pelo supervisor de saúde, ou um processo morto pelo OOM killer (128 + 9) |
| 125 | O `run` foi recusado ou o contêiner não conseguiu iniciar, ou o `create` recebeu opções sem sentido |
| 126, 127 | `run`: o programa não pode ser executado, ou não foi encontrado |
| 1 | Um erro do loader. A mensagem é impressa como `[loader] <message>` no stderr. Uma que o Docker também tem é impressa nas palavras do Docker: `Error response from daemon: <message>`, ou só a mensagem se for do cliente do Docker. |
| 2 | Erro de uso |

## Resumo dos comandos

| Forma | Significado |
| --- | --- |
| `loader <program> [args...]` | Executa um arquivo ELF Linux |
| `elfo build ...` | Constrói uma imagem |
| `elfo run ...` | Executa uma imagem |
| `elfo api` | Serve a Docker Engine API |
| `elfo compose ...` | Comandos do Compose |
| `loader <docker command> ...` | `exec`, `attach`, `diff`, `export`, `cp`, `create`, `start`, `stop`, `restart`, `kill`, `rm`, `ps`, `inspect`, `logs`, `wait`, `pause`, `unpause`, `top`, `stats`, `port`, `rename`, `update`, `events`, `volume`, `network`, `system`, `version`, `info`, `prune`, `images`, `tag`, `rmi`, `save`, `load`, `pull`, `import`, `history`, `commit`, `login`, `logout`, `push`, `search` |

Aliases: `image ls` e `image list` são `images`, `image rm` é `rmi`, `image inspect`, `image prune`, `container ls` (`ps`), `container rm` (`rm`), `buildx build` e `builder build` (`build`), e `builder prune`.
