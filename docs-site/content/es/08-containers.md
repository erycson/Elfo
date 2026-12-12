---
title: Contenedores
section: Guías
---

# Contenedores

Esta página cubre las partes del ciclo de vida del contenedor en las que Elfo difiere de Docker. Los nombres de los comandos y la mayoría de las opciones coinciden con Docker, por lo que solo se enumeran las diferencias.

## Registros y el registro de ejecución

Elfo no tiene daemon. El estado vive en archivos bajo `ELFO_HOME`:

- `containers\<name>\spec` y `state` son archivos `key=value`. `state` contiene `id`, `image`, `created`, `started`, `finished`, `exit` y `command`. `spec` contiene `file`, `service`, `project`, `rm`, `networks` e `index`. La salida del contenedor está en `containers\<name>\log`.
- Un contenedor en ejecución se registra en `run\<pid>`, donde el pid es el del proceso más externo del contenedor. El archivo incluye el nombre, la señal de detención, el período de gracia, las marcas de detenido y en pausa, la carpeta de control, el proceso hijo y los campos de salud.
- Un mutex de toda la máquina, `Local\elfo-registry-lock`, protege las actualizaciones del registro.
- Si un proceso registrado ya no existe, su registro se cierra con el código de salida 137.

## Nombres e ids

- Un id son 12 dígitos hexadecimales: un hash FNV del nombre y de la hora.
- Sin `--name`, Elfo genera un nombre del tipo `adjective_noun`, como `brave_elf`.
- Un nombre no debe estar vacío ni contener `/`, `\` o `:`. Un nombre en uso es un error.
- Los comandos que reciben un contenedor aceptan el nombre, el id, un prefijo único del id o el pid de un contenedor en ejecución.

## Inicio

`loader run IMAGE [args]` con opciones de Docker (el primer argumento empieza con `-` y no es `-f`) crea el registro y un archivo Compose de un solo servicio (`compose.json`, nombre de servicio `app`), y luego lo ejecuta.

- En primer plano, la salida va a la terminal y además se agrega al log del contenedor.
- Con `-d`, y con `start`, Elfo lanza `loader run -f <compose.json>` como un proceso desacoplado (nuevo grupo de procesos, oculto cuando es posible), con stdout y stderr agregados al log. El log sigue acumulándose a lo largo de los reinicios.
- `--rm` elimina el contenedor cuando termina.

Cada opción de Docker se asigna, se acepta sin efecto o es un error:

- Asignadas a claves de Compose: `-d`, `--name`, `-e/--env`, `--env-file`, `-p/--publish`, `--expose`, `-v/--volume`, `--mount`, `--tmpfs`, `--network/--net`, `--network-alias`, `-h/--hostname`, `--domainname`, `-u/--user`, `-w/--workdir`, `--entrypoint`, `--restart`, `--health-*`, `--no-healthcheck`, `-m/--memory`, `--pids-limit`, `--add-host`, `--dns*`, `-l/--label`, `--label-file`, `--stop-signal`, `--stop-timeout`, `--read-only`, `--privileged`, `--init`.
- Aceptadas con una advertencia de que no tienen efecto: las opciones que dependen de espacios de nombres del kernel, cgroups o dispositivos, por ejemplo `--cpu-shares`, `--cpuset-cpus`, `--memory-swap`, `--device`, `--ipc`, `--pid`, `--uts`, `--cgroup-parent`, `--gpus`, `--mac-address`, `--platform`, `--ip`.
- Aceptadas en silencio: `-i`, `-t`, `--sig-proxy`, `--oom-kill-disable`, `--disable-content-trust`, y algunas que reciben un valor y se ignoran, como `--pull`, `--log-driver`, `--log-opt`, `--cidfile`.
- Una opción desconocida se detiene con `unknown option: X (see `loader run --help`)`.

`-P` advierte que los puertos de la imagen no se publican automáticamente. `--network` acepta `none`, `host`, `bridge` y `default`, o el nombre de una red de usuario existente.

`-p` acepta `[ip:]host:container[/tcp|udp]`; TCP y UDP son tablas separadas, y `ip` limita la dirección en la que escucha el puerto del host.

## Detención

`stop` escribe una marca `stopped` en el registro y un archivo de control `elfo-ctl-<id>` con el número de señal en la carpeta de control del contenedor. Un hilo de control dentro del contenedor sondea esta carpeta cada 250 ms, toma el archivo y envía la señal a todos los procesos del contenedor, dejando al primer proceso (init) para el final. La señal es 15 por defecto, o el `stop_signal` del contenedor. Tras el período de gracia, 10 s por defecto o el valor de `stop_grace`, el árbol de procesos se termina.

| Comando | Notas |
| --- | --- |
| `stop -t N -s SIG` | Período de gracia y señal |
| `kill [-s SIG]` | La señal por defecto es 9. `SIGKILL` termina el contenedor de inmediato y lo marca como detenido. Las demás señales van al primer proceso sin período de gracia. |
| `restart` | `stop` seguido de `start` |
| `rm [-f] [-v] [-l]` | Un contenedor en ejecución necesita `-f`, que lo detiene con un período de gracia de 0 |
| `pause` / `unpause` | Suspenden y reanudan todo el árbol de procesos |
| `rename` | No se permite en un contenedor en ejecución |
| `wait` | Sondea cada 100 ms e imprime el código de salida |
| `logs` | `-f`, `--tail/-n`, `-t`, `--since`, `--until`, `--details`. Con `-t`, la marca de tiempo es la hora de impresión, no la hora de escritura. |
| `update` | Solo `--restart`, `-m/--memory`, `--pids-limit` y `--cpus`, aplicados en el siguiente inicio. Un contenedor que proviene de un archivo Compose falla con "belongs to a Compose file: edit the file instead". |

## El canal de control

`exec` necesita un contenedor en ejecución; `cp`, `diff`, `export` y `commit` también funcionan con uno detenido, sobre la capa guardada (véase abajo).

1. El cliente escribe `elfo-op-<id>-<n>.req`, una solicitud JSON.
2. El hilo de control del contenedor la renombra a `.run` e inicia un hilo de solicitud.
3. El hilo escribe el resultado en los archivos `.out` y `.err` y, por último, `.exit`.

Los tipos de solicitud son `exec`, `cp-out`, `cp-in`, `diff` y `dump`. El contenedor recuerda su entorno, su directorio de trabajo y su usuario, y los aplica a los procesos iniciados por `exec`.

Diferencias con Docker:

- `top` y `attach` necesitan un contenedor en ejecución, como en Docker. La capa escribible se guarda en el registro del contenedor (`layer.tar` y `layer.changes`): al terminar, cada pocos segundos mientras corre y antes de que `stop` o `kill` lo terminen a la fuerza.
- `exec -i` y `exec -t` funcionan como en Docker: `-i` transmite la entrada mientras el comando se ejecuta, `-t` le da un terminal simulado (con `-it` la entrada debe ser una consola, si no: `the input device is not a TTY`).
- Los volúmenes anónimos desaparecen con su contenedor.

## Comandos relacionados

`ps`, `inspect`, `top`, `stats`, `port`, `events`, `volume`, `network`, `system`, `version`, `info`, `images`, `tag`, `rmi`, `save`, `import`, `history`, `commit`, `login`, `logout`, `push`, `search`, `prune`, `image prune`, `builder prune` y `create` están todos implementados. `--format` acepta un subconjunto de las plantillas de Go (rutas de campos, `json`, `index`, `join`, `len`, `lower`, `upper`, `title`, `split`, comparaciones, `if`, `range`, `with` y el prefijo `table`).

`loader version` y `loader info` informan la plataforma como `linux/amd64`, el controlador de almacenamiento como `elfo-ram` y el aislamiento como `appcontainer`.
