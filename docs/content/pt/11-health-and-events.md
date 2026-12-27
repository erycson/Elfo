---
title: Saúde, reinícios e eventos
section: Guias
---

# Saúde, reinícios e eventos

## Health checks

Um health check vem de um `HEALTHCHECK` do Dockerfile, de um `healthcheck` do Compose ou das flags `--health-*` do `run`.

| Configuração | Padrão |
| --- | --- |
| `interval` | 30 s |
| `timeout` | 30 s |
| `start_period` | 0 |
| `retries` | 3 |
| `start_interval` | 5 s |

Formas de `test`: `NONE`, `CMD` e `CMD-SHELL` (executado como `/bin/sh -c`). As durações aceitam `30s`, `1m30s`, `500ms`, `1.5h` ou um número puro, que significa segundos. `start_interval` (`--health-start-interval`) é o intervalo entre verificações durante o período inicial.

Cada verificação roda em um fork oculto do contêiner, e a saída padrão e a de erro são guardadas juntas. Um timeout encerra a verificação, e um timeout ou um fork com falha conta como código -1. Nenhuma verificação roda enquanto o contêiner está pausado.

`inspect` (CLI e Engine API) mostra as últimas 5 verificações em `State.Health.Log`, como o Docker: `Start`, `End`, `ExitCode` e `Output` (os primeiros 4096 bytes).

Os status são `starting`, `healthy` e `unhealthy`. As falhas contam após o período inicial (`start_period`), ou depois que o contêiner já esteve saudável. `retries` falhas consecutivas tornam o contêiner `unhealthy`.

O estado é gravado em `elfo-health-<id>` na pasta de controle do contêiner, e um evento `health_status: <status>` é emitido quando ele muda.

## Políticas de reinício

| Política | Comportamento |
| --- | --- |
| `no`, `none` ou vazio | Sem reinício |
| `always` | Reinicia sempre que o contêiner termina |
| `unless-stopped` | Igual a `always` |
| `on-failure[:max]` | Reinicia em uma saída diferente de zero, até `max` vezes |

Quando a política não é "nunca" e a variável `ELFO_SUPERVISED` não está definida, um supervisor executa o contêiner novamente com `ELFO_SUPERVISED=1`. Ele espera com backoff exponencial, começando em 100 ms e dobrando até 60 s. A espera volta a 100 ms depois que o contêiner executou por 10 s. Cada reinício imprime `[loader] container exited with <code>; restarting`. O supervisor para quando o contêiner foi parado com `stop` ou `kill`, ou com Ctrl+C.

`RestartCount` no `inspect` é quantas vezes a política iniciou o contêiner de novo desde que ele foi iniciado à mão pela última vez. Um contêiner cujo loader é encerrado de fora (Gerenciador de Tarefas) termina com 137, que `on-failure` conta como falha.

Com uma política de reinício, um contêiner `unhealthy` é morto: todos os processos recebem `SIGKILL`, o loader espera 2 s e sai com o código 137, e o supervisor o reinicia. Sem uma política, o contêiner apenas é marcado como `unhealthy`, como no Docker.

## Parada

`stop` envia o sinal de parada do contêiner (padrão `SIGTERM`, ou `STOPSIGNAL` / `stop_signal` / `--stop-signal`) somente ao pid 1 (com `--init`, o `docker-init` o repassa ao programa). Um pid 1 sem tratador para o sinal o ignora. O período de tolerância é de 10 s, a menos que `stop_grace_period` ou `--stop-timeout` defina outro; depois disso, a árvore é encerrada. Veja [Contêineres](containers.md#parada).

## Eventos

Cada mudança de estado é anexada como uma linha JSON em `ELFO_HOME\events.jsonl`. Leia-os com `loader events` ou `elfo system events`.

Campos: `status`, `id`, `Type` (`container`, `image`, `volume` ou `network`), `Action`, `Actor` (`ID`, `Attributes`), `scope` (sempre `local`), `time`, `timeNano` e `from` para contêineres.

| Tipo | Ações |
| --- | --- |
| container | `create`, `destroy`, `start`, `stop`, `die`, `kill`, `restart`, `pause`, `unpause`, `rename`, `update`, `exec_create`, `exec_start`, `exec_die` (com `exitCode`), `exec_detach`, `attach`, `detach`, `top`, `copy`, `export`, `commit`, `health_status: <status>` |
| image | `tag`, `delete`, `save`, `import`, `push`, `load`, `pull` |
| volume, network | create, remove e ações relacionadas dos comandos `volume` e `network` |

## Logs

A saída de um contêiner é anexada a `containers\<name>\log` a cada inicialização, também a de um `run` em primeiro plano. `logs` a lê e escreve na saída de erro o que o contêiner escreveu nela. O Compose oferece `compose logs`.
