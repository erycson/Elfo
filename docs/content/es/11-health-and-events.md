---
title: Salud, reinicios y eventos
section: Guías
---

# Salud, reinicios y eventos

## Comprobaciones de salud

Una comprobación de salud proviene de un `HEALTHCHECK` de Dockerfile, de un `healthcheck` de Compose o de las opciones `--health-*` de `run`.

| Ajuste | Valor por defecto |
| --- | --- |
| `interval` | 30 s |
| `timeout` | 30 s |
| `start_period` | 0 |
| `retries` | 3 |
| `start_interval` | 5 s |

Formas de `test`: `NONE`, `CMD` y `CMD-SHELL` (se ejecuta como `/bin/sh -c`). Las duraciones aceptan `30s`, `1m30s`, `500ms`, `1.5h` o un número sin unidad que significa segundos. `start_interval` (`--health-start-interval`) es el intervalo entre comprobaciones durante el período de inicio.

Cada comprobación se ejecuta en un fork oculto del contenedor, y su salida estándar y de error se guardan juntas. Un tiempo de espera agotado termina la comprobación, y un tiempo agotado o un fork fallido cuenta como código -1. Ninguna comprobación se ejecuta mientras el contenedor está en pausa.

`inspect` (CLI y Engine API) muestra las últimas 5 comprobaciones en `State.Health.Log`, como Docker: `Start`, `End`, `ExitCode` y `Output` (los primeros 4096 bytes).

Los estados son `starting`, `healthy` y `unhealthy`. Los fallos cuentan después del período de inicio, o una vez que el contenedor ha estado sano. `retries` fallos consecutivos hacen que el contenedor pase a `unhealthy`.

El estado se escribe en `elfo-health-<id>` en la carpeta de control del contenedor, y se emite un evento `health_status: <status>` cuando cambia.

## Políticas de reinicio

| Política | Comportamiento |
| --- | --- |
| `no`, `none` o vacía | Sin reinicio |
| `always` | Reinicia siempre que el contenedor termine |
| `unless-stopped` | Igual que `always` |
| `on-failure[:max]` | Reinicia cuando la salida es distinta de cero, hasta `max` veces |

Cuando la política no es "nunca" y la variable `ELFO_SUPERVISED` no está definida, un supervisor vuelve a ejecutar el contenedor con `ELFO_SUPERVISED=1`. Espera con retroceso exponencial, empezando en 100 ms y duplicando hasta 60 s. La espera se restablece a 100 ms después de que el contenedor haya funcionado durante 10 s. Cada reinicio imprime `[loader] container exited with <code>; restarting`. El supervisor se detiene cuando el contenedor se ha detenido con `stop` o `kill`, o con Ctrl+C.

`RestartCount` en `inspect` es cuántas veces la política volvió a iniciar el contenedor desde que se inició a mano por última vez. Un contenedor cuyo cargador se termina desde fuera (Administrador de tareas) acaba con 137, que `on-failure` cuenta como fallo.

Con una política de reinicio, un contenedor `unhealthy` se termina: todos los procesos reciben `SIGKILL`, el cargador espera 2 s y sale con el código 137, y el supervisor lo reinicia. Sin política, el contenedor solo se marca como `unhealthy`, como en Docker.

## Detención

`stop` envía la señal de detención del contenedor (por defecto `SIGTERM`, o `STOPSIGNAL` / `stop_signal` / `--stop-signal`) solo al pid 1 (con `--init`, `docker-init` la entrega al programa). Un pid 1 sin manejador para ella la ignora. El período de gracia es de 10 s, a menos que `stop_grace_period` o `--stop-timeout` establezcan otro; después, el árbol se termina. Consulta [Contenedores](containers.md#detención).

## Eventos

Cada cambio de estado se agrega como una línea JSON a `ELFO_HOME\events.jsonl`. Léelos con `loader events` o `elfo system events`.

Campos: `status`, `id`, `Type` (`container`, `image`, `volume` o `network`), `Action`, `Actor` (`ID`, `Attributes`), `scope` (siempre `local`), `time`, `timeNano` y `from` para los contenedores.

| Tipo | Acciones |
| --- | --- |
| container | `create`, `destroy`, `start`, `stop`, `die`, `kill`, `restart`, `pause`, `unpause`, `rename`, `update`, `exec_create`, `exec_start`, `exec_die` (con `exitCode`), `exec_detach`, `attach`, `detach`, `top`, `copy`, `export`, `commit`, `health_status: <status>` |
| image | `tag`, `delete`, `save`, `import`, `push`, `load`, `pull` |
| volume, network | crear, eliminar y acciones relacionadas de los comandos `volume` y `network` |

## Logs

La salida de un contenedor se agrega a `containers\<name>\log` en cada inicio, también la de un `run` en primer plano. `logs` la lee y escribe en la salida de error lo que el contenedor escribió en ella. Compose ofrece `compose logs`.
