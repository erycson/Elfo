---
title: Configuración
section: Referencia
---

# Configuración

## Variables de entorno

### Variables que puedes definir

| Variable | Significado | Valor por defecto |
| --- | --- | --- |
| `ELFO_HOME` | Carpeta para imágenes, volúmenes, contenedores, eventos y credenciales | `%USERPROFILE%\.elfo` |
| `ELFO_ROOT` | Raíz del invitado en modo independiente | La carpeta del programa |
| `ELFO_TMPFS` | Prefijos de rutas del invitado separados por comas que se mantienen en RAM. `/` significa todo. | Sin definir: todo en disco |
| `ELFO_GROWS` | Tamaño del segmento de los archivos en RAM: `kb:N`, `mb:N` o `gb:N`, redondeado hacia arriba a 64 KB | `mb:2` |
| `ELFO_SANDBOX` | `0` sin aislamiento, `1` solo Job Object, en otro caso AppContainer más Job para `run <image>` | Sin definir |
| `ELFO_LIMIT_MEMORY` | Límite de memoria del contenedor, en bytes (véase [Aislamiento](isolation.md)) | la mitad de la RAM, por proceso |
| `ELFO_LIMIT_PROCESSES` | Máximo de procesos activos, para el Job Object | 256 |
| `ELFO_NO_TRAMP` | Si está definida (con cualquier valor), desactiva los stubs de salto para `syscall` y los accesos `fs:` | Sin definir |
| `ELFO_NO_FSGSBASE` | Si está definida (con cualquier valor), emula los accesos `fs:` en lugar de usar el registro FS | Sin definir |
| `ELFO_HUB` | URL base para `search` | `https://hub.docker.com` |
| `ELFO_CACHE_FRONTEND` | Frontend de Dockerfile de una compilación con `--cache-from`/`--cache-to`; `off` mantiene el constructor y el formato de caché de Elfo | `docker/dockerfile:1.29.0` |
| `LOADER_TRACE` | Si está definida, imprime líneas `[trace]` en stderr; `calls` imprime solo el recuento y el tiempo de cada llamada al sistema | Sin definir |
| `ELFO_DUMP` | Al salir, escribe el sistema de archivos en RAM como un tar de capa en el archivo indicado. Lo usa el `RUN` de Dockerfile. | Sin definir |
| `ELFO_KEEP_TEMP` | Si está definida (cualquier valor), un arranque no toca los archivos de capa que versiones anteriores dejaron en `%TEMP%` | Sin definir |
| `ELFO_API_TRACE` | Si está definida, `elfo api` imprime cada solicitud de BuildKit en stderr | Sin definir |
| `ELFO_GUI_TRACE` | Si está definida, el servidor X11 de `--gui` imprime en stderr los errores X que devuelve | Sin definir |

Para `run <image>`, el manifiesto (`mem_limit`, `pids_limit`, `deploy.resources.limits`) define las dos variables de límite. Consulta [Aislamiento](isolation.md).

### Variables de Compose

`COMPOSE_FILE`, `COMPOSE_PATH_SEPARATOR`, `COMPOSE_ENV_FILES`, `COMPOSE_DISABLE_ENV_FILE`, `COMPOSE_PROFILES`, `COMPOSE_PROJECT_NAME` y `COMPOSE_PARALLEL_LIMIT`. Consulta [Compose](compose.md).

### Variables internas

El cargador define estas variables para sus propios procesos hijos. No las definas a mano.

| Variable | Se usa para |
| --- | --- |
| `ELFO_SANDBOX_CHILD` | Marca el proceso hijo aislado |
| `ELFO_CHANNEL` | Identificadores de la tubería del intermediario (solicitud, respuesta, carpeta) |
| `ELFO_PACKAGE` | Identificadores de las secciones de memoria que transportan la imagen y el manifiesto |
| `ELFO_NETWORK` | Tipo de red: `bridge`, `none`, `internal`, `host` |
| `ELFO_CTL` | La carpeta de control del contenedor |
| `ELFO_ID` | Id en el registro del contenedor en ejecución |
| `ELFO_NAME` | Nombre del contenedor (también identifica los volúmenes anónimos) |
| `ELFO_SERVICE`, `ELFO_PROJECT` | Servicio y proyecto de Compose |
| `ELFO_SUPERVISED` | Marca una ejecución bajo el supervisor de reinicio |
| `ELFO_TEE_LOG` | Hace que una ejecución en primer plano copie su salida al log del contenedor |
| `ELFO_ATTACH` | Pipe, número de clientes que esperar y tamaño de la ventana de un contenedor cuya salida se sigue desde el primer byte |
| `ELFO_LIMIT_CPU_RATE`, `ELFO_LIMIT_CPU_WEIGHT`, `ELFO_LIMIT_CPUSET`, `ELFO_CGROUP` | Límites de CPU y de memoria tomados del manifiesto |
| `ELFO_OOM_WAKE` | Handle del evento que despierta al OOM killer |
| `ELFO_TEE_ROTATE`, `ELFO_TEE_QUIET` | Rotación del log; salida solo al log (contenedor desacoplado) |
| `ELFO_PIDSLOT`, `ELFO_PIDNS`, `ELFO_IPCNS` | Número del proceso y espacios de PID e IPC compartidos |
| `ELFO_HOSTNAME`, `ELFO_PORTS` | Hostname por defecto; puertos elegidos por el primer proceso |
| `ELFO_TTY` | El contenedor tiene un terminal simulado (`-t`) |

Todas las variables `ELFO_*` y `LOADER_TRACE` se eliminan del entorno del invitado.

## Estructura de ELFO_HOME

Consulta [Almacenamiento](storage.md#estructura-de-elfo_home) para ver la tabla de archivos y carpetas.

## Códigos de salida

| Código | Significado |
| --- | --- |
| 0 a 255 | El estado de salida del invitado (`exit & 0xff`) |
| 128 + n | El invitado murió por la señal `n` |
| 137 | Un contenedor cuyo proceso desapareció sin informar o cuyo cargador se terminó desde fuera, uno terminado por el supervisor de salud, o un proceso terminado por el OOM killer (128 + 9) |
| 125 | `run` se rechazó o el contenedor no pudo arrancar, o `create` recibió opciones sin sentido |
| 126, 127 | `run`: el programa no se puede ejecutar, o no se encuentra |
| 1 | Un error del cargador. El mensaje se imprime como `[loader] <message>` en stderr. Uno que Docker también tiene se imprime con las palabras de Docker: `Error response from daemon: <message>`, o solo el mensaje si es del cliente de Docker. |
| 2 | Error de uso |

## Resumen de comandos

| Forma | Significado |
| --- | --- |
| `loader <program> [args...]` | Ejecuta un archivo ELF de Linux |
| `elfo build ...` | Construye una imagen |
| `elfo run ...` | Ejecuta una imagen |
| `elfo api` | Sirve la Docker Engine API |
| `elfo compose ...` | Comandos de Compose |
| `loader <docker command> ...` | `exec`, `attach`, `diff`, `export`, `cp`, `create`, `start`, `stop`, `restart`, `kill`, `rm`, `ps`, `inspect`, `logs`, `wait`, `pause`, `unpause`, `top`, `stats`, `port`, `rename`, `update`, `events`, `volume`, `network`, `system`, `version`, `info`, `prune`, `images`, `tag`, `rmi`, `save`, `load`, `pull`, `import`, `history`, `commit`, `login`, `logout`, `push`, `search` |

Alias: `image ls` e `image list` son `images`, `image rm` es `rmi`, `image inspect`, `image prune`, `container ls` (`ps`), `container rm` (`rm`), `buildx build` y `builder build` (`build`), y `builder prune`.
