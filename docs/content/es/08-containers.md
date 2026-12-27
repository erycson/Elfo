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

`elfo run IMAGE [args]` con opciones de Docker (el primer argumento empieza con `-` y no es `-f`) crea el registro y un archivo Compose de un solo servicio (`compose.json`, nombre de servicio `app`), y luego lo ejecuta.

- En primer plano, la salida va a la terminal y además se agrega al log del contenedor.
- Un `run` en primer plano es un cliente del contenedor: `ctrl-p,ctrl-q` (o `--detach-keys`) sale de él en `run -it`, y cuando el cliente desaparece el contenedor sigue. Sin `-i` el programa no recibe entrada. Con una política de reinicio `run` termina con la primera ejecución del programa.
- `run` termina con el estado del programa. Cuando se rechaza o el contenedor no puede arrancar, termina con 125, con 126 si el programa no se puede ejecutar y con 127 si no se encuentra el programa. Un `create` con opciones sin sentido termina con 125.
- Las opciones cortas se pueden juntar en cualquier orden (`-di`, `-itv /a:/b`).
- Con `-d`, y con `start`, Elfo lanza `elfo run -f <compose.json>` como un proceso desacoplado (nuevo grupo de procesos, oculto cuando es posible), con stdout y stderr agregados al log. El log sigue acumulándose a lo largo de los reinicios.
- `--rm` elimina el contenedor cuando termina; cuando `run` vuelve, el registro ya no existe y el nombre está libre. Se rechaza junto con una política de reinicio, como en Docker.
- Cuando termina el primer proceso de un contenedor, lo que dejó en ejecución dentro del contenedor se mata enseguida, como hace Linux con un espacio de nombres de PID (también con `ELFO_SANDBOX=0`).

Cada opción de Docker se asigna, se acepta sin efecto o es un error:

- Asignadas a claves de Compose: `-d`, `--name`, `-e/--env`, `--env-file`, `-p/--publish`, `--expose`, `-v/--volume`, `--mount`, `--tmpfs`, `--network/--net`, `--network-alias`, `-h/--hostname`, `--domainname`, `-u/--user`, `-w/--workdir`, `--entrypoint`, `--restart`, `--health-*`, `--no-healthcheck`, `-m/--memory`, `--pids-limit`, `--add-host`, `--dns*`, `-l/--label`, `--label-file`, `--stop-signal`, `--stop-timeout`, `--read-only`, `--privileged`, `--init`, `--gui`.
- Implementadas o validadas como en Docker (véase "Opciones de seguridad, espacios de nombres y dispositivos" más abajo): `--cap-add/--cap-drop`, `--security-opt`, `--group-add`, `--sysctl`, `--init`, `--ip/--ip6/--link-local-ip/--mac-address`, `--ipc`, `--pid`, `--uts`, `--userns`, `--cgroupns`, `--cgroup-parent`, `--runtime`, `--isolation`, `--device`, `--device-cgroup-rule`, `--gpus`, `--storage-opt`, `--annotation`, `--volume-driver`, `--platform`, `--sig-proxy`, `--detach-keys`.
- Aceptadas sin efecto: `--disable-content-trust`; el valor de `-a`/`--attach` se ignora. `--pull` (`missing` por defecto, `always`, `never`) decide si la imagen se descarga antes, `--cidfile` escribe el id del contenedor en un archivo, y `--log-driver` y `--log-opt` se asignan a `logging` (`max-size`, `max-file`; `none` no guarda log).
- Una opción desconocida se detiene con `unknown option: X (see `elfo run --help`)`.

`-P` publica los puertos expuestos de la imagen en puertos libres del host. `--network` acepta `none`, `host`, `bridge`, `default` y `container:<nombre o id>` (la red de otro contenedor), o el nombre de una red de usuario existente.

`-p` acepta `[ip:]host:container[/tcp|udp]`; TCP y UDP son tablas separadas, y `ip` limita la dirección en la que escucha el puerto del host.

## Detención

`stop` escribe una marca `stopped` en el registro y un archivo de control `elfo-ctl-<id>` con un número de señal por línea en la carpeta de control del contenedor, de modo que las señales enviadas una tras otra (`kill`, `stop`) llegan todas, en orden. Un hilo de control dentro del contenedor despierta cuando la carpeta cambia (y la revisa al menos cada 250 ms), toma el archivo y envía la señal solo al primer proceso (pid 1), como Docker. La señal es 15 por defecto, o el `stop_signal` del contenedor. Tras el período de gracia, 10 s por defecto o el valor de `stop_grace`, el árbol de procesos se termina.

El pid 1 es el init del espacio de nombres de PID del contenedor y se trata como en Linux (`pid_namespaces(7)`): una señal para la que no tiene manejador no hace nada, venga del propio contenedor (`raise`, `kill 1`, también desde `exec`) o de `kill -s` y `stop`. `SIGKILL` y `SIGSTOP` solo funcionan desde fuera del contenedor (`elfo kill`, `elfo stop`, el eliminador por falta de memoria); enviadas desde dentro se descartan y `kill` devuelve 0 igualmente. `kill -1` nunca alcanza al pid 1. Un fallo del pid 1 (un `SIGSEGV` real, `abort`) sí lo termina. Por eso, un programa sin manejador de `SIGTERM` hace que `stop` espere el período de gracia y termine con 137; `--init` lo evita. Un programa ejecutado directamente (`elfo ./prog`) también es el pid 1, pero Ctrl+C y el cierre de la terminal siguen terminándolo.

Un proceso cuyo padre terminó pasa a ser hijo del pid 1 (o del `PR_SET_CHILD_SUBREAPER` más cercano por encima de él), como en Linux: el pid 1 recibe `SIGCHLD` cuando termina y lo recoge con `wait`, también si ya había terminado o si lo inició `exec`. Un programa que nunca espera deja zombis; con `--init`, `docker-init` los recoge.

| Comando | Notas |
| --- | --- |
| `stop -t N -s SIG` | Período de gracia y señal |
| `kill [-s SIG]` | La señal por defecto es 9. `SIGKILL` termina el contenedor de inmediato y lo marca como detenido. Las demás señales van al primer proceso sin período de gracia. |
| `restart` | `stop` seguido de `start`; un contenedor `--rm` se queda, con sus archivos, y desaparece cuando termina por sí mismo |
| `rm [-f] [-v] [-l]` | Un contenedor en ejecución necesita `-f`, que lo detiene con un período de gracia de 0 |
| `pause` / `unpause` | Detienen y reanudan todos los hilos del programa. Un contenedor en pausa sigue respondiendo a lecturas de su `/proc`, a `top` y `cp`; `exec`, `attach` y `start` se rechazan, no se ejecuta ninguna prueba de salud, y `stop` quita la pausa para entregar la señal. `kill` también, salvo que el contenedor tenga su propia señal de parada (`--stop-signal`, `STOPSIGNAL`) y esta sea otra: esa señal espera a `unpause` |
| `rename` | También un contenedor en ejecución; los demás lo encuentran por el nombre nuevo |
| `wait` | Sondea cada 100 ms e imprime el código de salida |
| `logs` | `-f`, `--tail/-n`, `-t`, `--since`, `--until`. Elfo registra cuándo se escribe cada línea, y `-t` y los filtros de tiempo usan esa hora. Lo que el contenedor escribió en la salida de error sale por la salida de error. `--details` se acepta y no tiene efecto. |
| `update` | `--restart`, `-m`, `--memory-swap`, `--memory-reservation`, `--kernel-memory`, `--pids-limit`, `--cpus`, `-c`, `--cpu-period`, `--cpu-quota`, `--cpu-rt-*`, `--cpuset-*`, `--blkio-weight`. Un contenedor en ejecución recibe los nuevos límites al instante. Esto también vale para los contenedores creados por Compose. |

## El canal de control

`exec` necesita un contenedor en ejecución; `cp`, `diff`, `export` y `commit` también funcionan con uno detenido, sobre la capa guardada (véase abajo).

1. El cliente escribe `elfo-op-<id>-<n>.req`, una solicitud JSON.
2. El hilo de control del contenedor la renombra a `.run` e inicia un hilo de solicitud.
3. El hilo escribe el resultado en los archivos `.out` y `.err` y, por último, `.exit`.

Los tipos de solicitud son `exec`, `cp-out`, `cp-in`, `diff` y `dump`. El contenedor recuerda su entorno, su directorio de trabajo y su usuario, y los aplica a los procesos iniciados por `exec`.

Diferencias con Docker:

- `top` y `attach` necesitan un contenedor en ejecución, como en Docker. `top` muestra las líneas de comando de los programas, según las opciones de `ps` recibidas (`-ef` por defecto; también `aux` y `-o`, `-eo` con una lista de columnas). Los PID son los del contenedor, como los muestra `ps` dentro de él (el primer proceso es 1), y no los de la máquina, como en Docker: aquí esos son los de Windows, que no dicen nada al programa. `inspect` tiene en `State.Pid` el PID de Windows del proceso que ejecuta el primer programa del contenedor, como en Docker, y 0 cuando no hay ninguno (terminó, o está entre dos ejecuciones de una política de reinicio). Quien termina ese proceso a la fuerza termina el contenedor con 137, como hace en Docker un `SIGKILL` de fuera (`OOMKilled` sigue en `false`): una política de reinicio lo cuenta como fallo, y lo que escribió se conserva como se describe abajo. Un usuario que no sea root aparece por su número. La capa escribible se guarda en el registro del contenedor (`layer.tar` y `layer.changes`): al terminar, cada pocos segundos mientras corre y antes de que `stop` o `kill` lo terminen a la fuerza. Un loader terminado por la fuerza (Administrador de tareas, un fallo) no pierde nada: el lanzador que está por encima, que retiene con él los archivos en memoria, escribe la capa. Si también se termina el lanzador, queda lo último que se guardó, así que se pierden las escrituras de los últimos segundos. Fuera del AppContainer los archivos que se están guardando van en `ELFO_HOME\layers`, y cada arranque borra los de las ejecuciones terminadas. Los que versiones anteriores dejaron en `%TEMP%` solo se borran si ningún proceso tiene el número de su nombre, si son anteriores al último arranque de la máquina o tienen más de 24 horas, y si ni esta carpeta, ni la predeterminada, ni una que indique una ejecución en el AppContainer tiene la ejecución en su registro.
- `exec -i` y `exec -t` funcionan como en Docker: `-i` transmite la entrada mientras el comando se ejecuta, `-t` le da un terminal simulado (con `-it` la entrada debe ser una consola, si no: `the input device is not a TTY`).
- El terminal de `-t` (`run`, `exec`, `start -ai`, Compose y la API) es un solo objeto del contenedor, compartido por sus procesos. Los ajustes (`stty`), el tamaño, la sesión y el grupo en primer plano son del terminal: un hijo lee las teclas, y un editor devuelve al shell los ajustes que tenía. `^C`, `^\` y `^Z` llegan al grupo en primer plano aunque nadie esté leyendo, un proceso en segundo plano que lee se detiene con `SIGTTIN`, y un nuevo tamaño de ventana llega como `SIGWINCH`. El lanzador del contenedor sostiene el terminal, y `run -it`, `start -ai` y `attach` son clientes suyos: `ctrl-p,ctrl-q` (o `--detach-keys`) deja el contenedor en ejecución, y cerrar la ventana también, salvo que el primer proceso termine con el `SIGHUP` que `run` reenvía, como en Docker. `--rm` sigue eliminando el contenedor cuando termina.
- `attach` pasa la entrada a un contenedor creado con `-i` (con `--no-stdin`, no), pone la consola en modo crudo cuando hay terminal, y sale con el estado del contenedor, o 0 cuando las teclas lo desacoplan. Cuando la entrada de un cliente termina, la de un contenedor sin terminal solo se cierra si se creó acoplado (`run -i`), y sigue abierta con `run -di`. El cliente muestra la salida hasta que el contenedor termina, también después de que su propia entrada se acabó. Un `run` en primer plano sin `-t` y `compose run` son clientes de la misma forma: otros pueden acoplarse junto a ellos, y cuando el cliente desaparece el contenedor continúa. Lo mismo vale con `ELFO_SANDBOX=0` y `1`.
- `rm` conserva los volúmenes anónimos; `rm -v` y `--rm` los eliminan.

## Opciones de seguridad, espacios de nombres y dispositivos

Elfo no tiene kernel, así que cada opción de abajo se simula dentro del loader y se comporta como la de Docker. Los valores no válidos fallan con el mensaje del propio Docker.

| Opción (clave de Compose) | Comportamiento |
| --- | --- |
| `--cap-add`, `--cap-drop`, `--privileged` (`cap_add`, `cap_drop`, `privileged`) | Conjuntos de capacidades reales, a partir del conjunto predeterminado de Docker. Primero se aplica `--cap-drop` y después `--cap-add`; se acepta `ALL`. `capget`, `capset` y `prctl` funcionan, y `/proc/self/status` muestra `CapInh`, `CapPrm`, `CapEff`, `CapBnd`, `CapAmb`. Sin `DAC_OVERRIDE` (`--cap-drop DAC_OVERRIDE` o `ALL`), root obedece los permisos de archivo como cualquier usuario; con `DAC_READ_SEARCH` sigue leyendo todos los archivos y carpetas. Sin `CHOWN` ni `FOWNER` solo cambia lo que es suyo. Un nombre desconocido falla con `Unknown capability to add/drop: "X"`. |
| `--security-opt` (`security_opt`) | `no-new-privileges` define `NoNewPrivs` en `/proc/self/status`. Se aceptan `seccomp`, `apparmor`, `label`, `systempaths` y `writable-cgroups`. Cualquier otro falla con `invalid --security-opt`. |
| `--group-add` (`group_add`) | Los nombres se resuelven en `/etc/group` (error: `Unable to find group X`); los números se usan tal cual. Los grupos aparecen en `Groups:` de `/proc/self/status`. |
| `--sysctl` (`sysctls`) | Solo las claves que Docker permite (`net.*`, `fs.mqueue.*`, `kernel.msg*`, `kernel.sem`, `kernel.shm*`); las demás fallan con `sysctl "X" is not whitelisted`. Los valores aparecen en `/proc/sys`. Escribir en `/proc/sys` falla con `EROFS`, salvo que el contenedor sea privilegiado. |
| `--init` (`init`) | El programa corre como pid 2 bajo un pid 1 llamado `docker-init`. `/proc/1` existe, el padre del programa es 1 y una señal al pid 1 (`kill 1`, `kill -s`, `stop`) se entrega al programa, que la recibe como cualquier proceso. `SIGKILL` y `SIGSTOP` enviadas desde dentro al pid 1 no hacen nada. |
| `--ip`, `--ip6`, `--link-local-ip`, `--mac-address` (`ipv4_address`, `ipv6_address`, `link_local_ips`, `mac_address`) | Dirección fija en una red definida por el usuario (en la red predeterminada `run` falla con `user specified IP address is supported on user defined networks only`). Los demás contenedores de la red la alcanzan, el contenedor ve `eth0` (`/proc/net`, `/sys/class/net/eth0`) con esa IP y MAC, e `inspect` las muestra. Sin `--mac-address`, la MAC es `02:42:` más la IP. |
| `--isolation` (`isolation`) | `default`: AppContainer con menos privilegios (LPAC). `compat`: AppContainer normal (vea [Aislamiento](isolation.md)). Los valores de Docker en Windows se rechazan, como en Docker sobre Linux. |
| `--ipc`, `--pid`, `--uts`, `--userns`, `--cgroupns`, `--cgroup-parent`, `--runtime` | Validadas con los mensajes de Docker (`invalid IPC mode`, `invalid PID mode`, `unknown or invalid runtime name`, ...) y mostradas por `inspect`. `--uts host` usa el nombre de la máquina Windows. `pid: host` y `container:x` comparten el espacio de procesos entre contenedores, y los modos de `ipc` `shareable`, `host` y `container:x` comparten IPC SysV, colas POSIX y `/dev/shm`. Un contenedor iniciado por una versión de Elfo con otro formato de la tabla de procesos no participa: `--pid container:x` sobre él se rechaza, y `pid: host` lo deja fuera; reinícielo. `--ipc container:x` sobre uno con otras estructuras en la memoria también se rechaza. |
| `--device`, `--device-cgroup-rule` | Se aceptan los dispositivos que el invitado tiene (`/dev/null`, `zero`, `full`, `random`, `urandom`, `tty`, `console`, `ptmx`). `/dev/snd` da al contenedor el sonido de Windows, con el micrófono (véase [Sonido](#sonido)). `/dev/input` le da los mandos de juego (véase [Programas gráficos](#programas-gráficos)). `/dev/dri` le da la tarjeta gráfica (véase [Tarjeta gráfica](#tarjeta-gráfica)). Un archivo o carpeta de Windows se monta en la ruta del contenedor. Cualquier otro dispositivo falla con `error gathering device information while adding custom device`. Las reglas se comprueban con el formato de Docker. |
| `--gpus` | Da al contenedor la tarjeta gráfica de Windows (véase [Tarjeta gráfica](#tarjeta-gráfica)). El controlador puede omitirse o ser `nvidia`; otro controlador, o un equipo sin Vulkan, falla con el `could not select device driver ... with capabilities: [[gpu]]` de Docker. |
| `--storage-opt` | Falla con el error que da Docker en un equipo sin ese soporte (`--storage-opt is supported only for overlay over xfs with 'pquota' mount option`). |
| `--annotation`, `--volume-driver`, `--platform` | Las anotaciones se guardan y las muestra `inspect`. Solo existe el controlador de volúmenes `local`. La plataforma debe ser `linux/amd64`. |
| `--sig-proxy` | Las señales del cliente van al primer proceso del contenedor, y el comando sigue esperando: Ctrl+C es `SIGINT`, Ctrl+Break `SIGQUIT`, una ventana cerrada `SIGHUP`, como en Linux (la línea de comandos de Docker para Windows envía `SIGTERM`), el fin de la sesión de Windows `SIGTERM`. `run` las reenvía siempre; `start -a` y `attach`, solo a un contenedor sin terminal, pues en uno con terminal las teclas van a él. Con `--sig-proxy=false` (`run`, `attach`) Ctrl+C termina solo el cliente, con 130, y el contenedor continúa. |
| `use_api_socket` | Entrega al contenedor el socket de la API de Docker (véase [API de Docker](#api-de-docker)). |

### Dispositivos CDI

Como en Docker, `--device proveedor.com/clase=nombre` (también en `devices` de Compose y en `RUN --device`) añade lo que enumera una especificación [CDI](https://github.com/cncf-tags/container-device-interface): variables de entorno, montajes, nodos de dispositivo, grupos y [hooks](#hooks-de-cdi). Las especificaciones son los archivos `.json` y `.yaml` de `ELFO_HOME\etc\cdi` y `ELFO_HOME\var\run\cdi` (el segundo prevalece), y `docker info` enumera sus dispositivos. El `hostPath` de un montaje es una ruta de Windows; un nodo de dispositivo es uno que `--device` acepta. Sin especificación, `nvidia.com/gpu` es la tarjeta de `--gpus`. En una compilación, un dispositivo exige `--allow device`, salvo que la especificación lo anote con `org.mobyproject.buildkit.device.autoallow`, y uno que nadie tiene se omite, salvo que sea `required`.

#### Hooks de CDI

Los `hooks` de una especificación se ejecutan en los puntos del ciclo de vida de OCI, como los ejecuta `runc` para Docker: `prestart`, `createRuntime`, `createContainer`, `startContainer`, `poststart` y `poststop`, cada uno con sus `args`, `env` y `timeout`, y el estado del contenedor en JSON por la entrada. La carpeta del bundle tiene un `config.json` con `root.path`, el proceso, el hostname y las anotaciones. Un hook que falla antes o justo después del arranque hace que el arranque falle con lo que el hook escribió, como cualquier arranque fallido (`run` sale con 125, `start` con 1, y el contenedor queda `Created` con estado 128); un `poststop` que falla es solo un aviso. El `path` es del host, salvo en `startContainer`, donde es del contenedor; una ruta que empieza por `/` queda dentro de `ELFO_HOME`.

- Un programa **Linux** (ELF o `#!`) se ejecuta dentro del contenedor, donde `root.path` es `/`, así que cambia el rootfs directamente (como hace `nvidia-ctk` con los enlaces, la caché del enlazador y los permisos).
- Un programa **Windows** se ejecuta en el host. Como el rootfs vive en memoria, recibe una copia en la carpeta que indica `root.path`, y lo que cambia allí vuelve al contenedor. Sin `env`, hereda el de Elfo. Los nombres que Windows rechaza usan los mismos caracteres sustitutos que WSL, y los enlaces del rootfs no se copian.
- `poststop` ve el rootfs tal como lo dejó el contenedor, en una copia dentro del bundle (vacía si el contenedor fue matado antes de poder hacerla).

## Programas gráficos

`run --gui` (clave de Compose `x-elfo-gui: true`) muestra las ventanas de programas Linux, Wayland o X11, como ventanas de Windows. No hay VNC, ni un servidor X aparte, ni nada que instalar: el contenedor recibe un compositor Wayland y un servidor X11 que forman parte de Elfo, con `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` y `DISPLAY=:0` ya definidos (también en `exec`).

```powershell
elfo run --gui mi-imagen mi-programa
```

- Cada ventana del programa, y cada popup, es una ventana de Windows, con la barra de título de Windows. Funcionan el ratón, la rueda, el teclado (con la distribución de Windows, incluido AltGr), redimensionar (dentro de los tamaños mínimo y máximo que pide el programa), maximizar y cerrar, y también el cursor propio del programa.
- El texto y las imágenes copiados en un programa pasan al portapapeles de Windows (imágenes como `image/png`), y lo copiado en Windows se puede pegar en el programa. Como en Linux, un programa solo lee o escribe el portapapeles mientras una de sus ventanas tiene el teclado.
- Los programas arrastran y sueltan entre sus ventanas como en Linux (XDND y `wl_data_device`), también de un programa Wayland a un programa X11 del mismo contenedor y viceversa. Los archivos, carpetas y texto arrastrados desde Windows se pueden soltar en un programa. Los archivos se copian al contenedor, en `/tmp/.elfo-drop`, y el programa recibe sus direcciones `file://`. Un arrastre que sale de las ventanas del programa continúa como un arrastre de Windows: los archivos se copian en `%USERPROFILE%\.elfo\drag` y se pueden soltar en el escritorio o en cualquier programa de Windows.
- El compositor se ejecuta dentro del sandbox; al proceso dueño de las ventanas solo llegan los píxeles terminados, por memoria compartida. Necesita el sandbox (con `ELFO_SANDBOX=0` no hay ventanas).
- Protocolos: `wl_compositor`, `wl_subcompositor`, `wl_shm`, `wl_seat` (puntero y teclado), `wl_output`, `wl_data_device_manager` (portapapeles), `xdg_wm_base`, `xdg-decoration`.
- X11: el protocolo principal (ventanas, dibujo, pixmaps, eventos, selecciones), las extensiones XKEYBOARD, XInput2 (con desplazamiento suave), MIT-SHM, RENDER y BIG-REQUESTS y las tareas de un gestor de ventanas, así que no hace falta otro (una imagen puede ejecutar el suyo, ver abajo). Las fuentes del núcleo X se dibujan con la Consolas de Windows. Los programas X también tienen el portapapeles de Windows.
- Un juego puede retener el ratón: puntero bloqueado o confinado y movimiento relativo (Wayland `zwp_pointer_constraints_v1` y `zwp_relative_pointer_manager_v1`; en X11, grabs y el movimiento en bruto de XInput 2). Windows lo suelta al cambiar a otra ventana (Alt+Tab). La pantalla completa a menor resolución también funciona (`wp_viewporter`, `xdg_output`).
- Mandos de juego: con `--device /dev/input`, los mandos de Windows están en `/dev/input` como dispositivos evdev (`event0`..) y joydev (`js0`..). Uno que Windows ve por XInput (Xbox y compatibles) es un mando de Xbox 360, con vibración. El force feedback es el del kernel: vibración, efectos periódicos y ganancia en los mandos con dos motores, como Linux los emula ahí, y, en los volantes y joysticks de la clase HID PID, todos los efectos que tienen, ganancia y autocentrado, como hace `hid-pidff`; los efectos terminan cuando el programa cierra el dispositivo. Un Switch Pro Controller o Joy-Con se toma como lo hace `hid-nintendo`, con calibración y HD rumble. Cualquier otro joystick o gamepad se lee por HID y conserva su nombre, sus ids, sus botones y sus ejes, asignados como lo hace `hid-input` de Linux; un DualShock 4 o DualSense se asigna como `hid-playstation`, con vibración. Como hacen esos dos controladores del kernel, un mando PlayStation o Switch tiene además un segundo dispositivo con su acelerómetro y giroscopio, calibrados y con marca de tiempo, y uno de PlayStation un dispositivo multitáctil para el panel táctil; sus luces están en `/sys/class/leds` (las escribe un contenedor privilegiado, ya que Docker monta `/sys` de solo lectura) y su batería en `/sys/class/power_supply`. Como en Linux, un mando conectado o desconectado con el contenedor en marcha aparece o desaparece ahí, con eventos de inotify, y en `/sys/class/input`; leer uno desconectado falla con `ENODEV`. Funciona también sin `--gui`.
- OpenGL (hasta 4.5) funciona en Wayland, en X11 con GLX y con EGL: Mesa dibuja con el procesador dentro del contenedor (instala `mesa-dri-gallium` en Alpine, `libgl1-mesa-dri` en Debian).
- El dibujo lo hace el procesador, en memoria compartida, salvo que el contenedor tenga la [tarjeta gráfica](#tarjeta-gráfica).
- Probado con el terminal `foot`, `xterm`, `xclock` y `xeyes` de Alpine y con los programas de prueba del propio Elfo (`fixtures/musl/wayland.c` y `x11.c`), y con programas GTK 3, GTK 4, Qt 5 (`keepassxc`, por X11) y Qt 6 (`qterminal`), en Wayland y en X11. Con la extensión SHAPE, las ventanas no rectangulares conservan su forma en Windows (`xeyes` muestra solo los ojos), y donde una ventana no recibe el puntero el clic va a lo que hay debajo.

### Escritorios completos

Cuando un programa del contenedor se convierte en el gestor de ventanas de X11, como hace un entorno de escritorio, toda la pantalla X se muestra como una sola ventana de Windows, sin bordes y del tamaño de la pantalla principal, y el gestor de ventanas del invitado coloca, decora y enfoca las ventanas que hay dentro. XFCE 4 de Alpine funciona así: panel, menús, iconos del escritorio, terminal, gestor de archivos, mover, maximizar y cerrar ventanas.

![XFCE de Alpine en un contenedor de Elfo en Windows](../../assets/xfce.jpg)

```dockerfile
FROM alpine:3.22
RUN apk add --no-cache xfce4 xfce4-terminal dbus dbus-x11 font-dejavu adwaita-icon-theme
RUN dbus-uuidgen --ensure=/etc/machine-id
ENV XDG_SESSION_TYPE=x11
CMD ["dbus-launch", "--exit-with-session", "startxfce4"]
```

```powershell
elfo build -t mi-escritorio .
```

```powershell
elfo run --gui mi-escritorio
```

- `ENV XDG_SESSION_TYPE=x11` indica a Elfo que la imagen es un escritorio: los toolkits se dirigen a X11 (`GDK_BACKEND=x11`, `QT_QPA_PLATFORM=xcb`) y no se define `WAYLAND_DISPLAY`, para que ningún programa abra una ventana fuera del escritorio.
- Teclas como Alt+F4 van al escritorio. Salga de él con Alt+Tab o la barra de tareas de Windows; cerrar la ventana "Elfo" desde la barra de tareas termina la sesión.
- La pantalla empieza con el tamaño del monitor principal y sigue su resolución; `xrandr` lista los tamaños comunes, cambia a uno de ellos y acepta modos nuevos. No hay D-Bus de sistema, así que lo que depende de él, como la gestión de energía, no está disponible.

## Tarjeta gráfica

Con `--gpus all` (en Compose, `gpus` o una reserva de dispositivo), `--device /dev/dri`, `-v /dev/dri:/dev/dri` o `--privileged`, el contenedor usa la tarjeta gráfica de Windows. No hay que instalar nada en Windows aparte del controlador de la propia tarjeta.

```powershell
elfo run --gui --gpus all my-image vkcube
```

- Vulkan: Elfo añade al contenedor un controlador (`/usr/share/vulkan/icd.d/elfo.json`) que pasa cada llamada a la Vulkan de Windows. La imagen necesita el cargador Vulkan (`vulkan-loader` en Alpine, `libvulkan1` en Debian). Con `--gui`, los programas presentan en ventanas Wayland y X11.
- OpenGL y OpenGL ES: Mesa los dibuja sobre Vulkan (Zink). Elfo define `GALLIUM_DRIVER=zink` cuando la imagen tiene el cargador Vulkan y ninguna de `GALLIUM_DRIVER`, `MESA_LOADER_DRIVER_OVERRIDE` y `LIBGL_ALWAYS_SOFTWARE` está definida. Instale Mesa como para dibujar sin la tarjeta.
- Cada fotograma terminado se copia de vuelta a memoria y se entrega al compositor, por lo que las ventanas muy grandes cuestan más que en Linux.
- Con una tarjeta NVIDIA hay CUDA, NVML y `nvidia-smi`, como en Docker con el NVIDIA container toolkit. En una imagen con glibc (Debian, Ubuntu), en un Windows con WSL instalado, el contenedor recibe lo que le da Docker en WSL2: `/dev/dxg`, cuyas llamadas Elfo pasa al kernel gráfico de Windows, y las bibliotecas Linux de NVIDIA y Microsoft (`libcuda`, `libnvidia-ml`, `libdxcore`, `nvidia-smi`), leídas de este equipo cuando el contenedor arranca y nunca copiadas. Los programas que usan la API del controlador, la biblioteca de ejecución de NVIDIA (`libcudart`) o PyTorch funcionan en la tarjeta. Como en WSL2, no hay nodos `/dev/dri` ni `/dev/nvidia*`.
- En una imagen sin glibc (Alpine), o sin WSL en Windows, la `libcuda.so.1` y la `libnvidia-ml.so.1` de Elfo pasan cada llamada a `nvcuda.dll` y `nvml.dll` de Windows, y `nvidia-smi` ejecuta el de Windows. Solo la API del controlador y NVML funcionan así: `libcudart` comprueba la integridad del controlador, que una biblioteca intermediaria no supera (`Error 103: integrity checks failed`). No se lista ningún proceso de Windows y las opciones que cambian la tarjeta se rechazan con `Insufficient Permissions`.
- Un hijo creado con `fork` por un proceso que usó la tarjeta no la tiene: en CUDA recibe `CUDA_ERROR_NOT_INITIALIZED`, como en Linux. Un programa que ese hijo ejecute tiene CUDA mediante `/dev/dxg`, pero no Vulkan: dibuja OpenGL con el procesador y no ve ninguna tarjeta Vulkan (un editor que abre el juego que ejecuta, por ejemplo), y tampoco llega a CUDA por las bibliotecas intermediarias. El controlador gráfico de Windows queda en la memoria del proceso creado con `fork`, sin sus hilos ni conexiones, y no puede iniciarse de nuevo allí.
- Probado con una NVIDIA RTX 3090 (`nvidia-smi`, `libcudart` 11 y 12, entrenamiento con PyTorch 2.15 en Debian, un kernel CUDA y callbacks, `vulkaninfo`, `vkcube` en Wayland, XCB y Xlib, `glxgears` y `es2gears` de Alpine).

## Sonido

Los programas Linux suenan a través de Windows. Elfo tiene su propio servidor PulseAudio dentro del contenedor: no hay nada que instalar en el host, y `PULSE_SERVER` ya está definido.

| Cómo se ejecuta el contenedor | Reproducción | Micrófono |
|---|---|---|
| `run --gui` | Sí | No |
| `run --device /dev/snd`, `run --privileged` | Sí | Sí |
| `-v /run/user/1000/pulse:/run/user/1000/pulse` (o el propio socket), como en un host Linux | Sí | Sí |
| En los demás casos | No | No |

```powershell
elfo run --device /dev/snd my-image paplay /sounds/bell.wav
```

- Cada flujo de un programa es un flujo del dispositivo predeterminado de Windows: sigue el mezclador de volumen de Windows y el cambio de dispositivo predeterminado. `pactl` lista y cambia flujos, volúmenes y silencio.
- Formatos de muestra de 8 bits a float de 32 bits, A-law y μ-law, cualquier frecuencia y hasta 32 canales; Windows remuestrea y reparte los canales.
- Un programa que habla PulseAudio solo necesita la biblioteca cliente (`libpulse`). Un programa que solo habla ALSA funciona con `--device /dev/snd` (o `--privileged`), sin plugin en la imagen: el contenedor tiene los dispositivos del kernel `controlC0`, `pcmC0D0p` y `pcmC0D0c` de una tarjeta, `Elfo`, con transferencia por `mmap` o lectura/escritura y `poll`, y sus entradas en `/sys/class/sound` (y en `/proc/asound` cuando es privilegiado, porque en los demás casos Docker lo oculta). Reproduce y graba en los dispositivos predeterminados de Windows, y su mezclador (`amixer`, `alsamixer`) es el volumen y el silencio de ellos: cambiarlo los cambia en Windows. Como en una tarjeta sin mezcla por hardware, un programa a la vez tiene cada dispositivo `hw`, de este contenedor o de otro que haya recibido la tarjeta (otro recibe `Resource busy`), y el dispositivo `default` pasa por `dmix` y `dsnoop`, que lo comparten (con `/dev/snd/timer`). También como en Linux: las páginas de estado y control se pueden mapear, los dos sentidos se pueden enlazar, los descriptores se pueden pasar a otro proceso, y los nodos son `root:audio` (gid 29) con modo 0660. MIDI también funciona: el secuenciador (`/dev/snd/seq`, de modo que `aplaymidi`, `aconnect`, `aseqdump` y los sintetizadores de software se ven entre sí, también entre contenedores, como en un solo host Linux) tiene un puerto `Midi Through` y, para la tarjeta 0, un puerto por cada dispositivo MIDI de Windows, que `/dev/snd/midiC0D0` (`amidi`) ofrece como MIDI en bruto. Como en una tarjeta de sonido USB, no hay dispositivo `hwdep`.
- El servidor se ejecuta dentro del sandbox, y de él solo salen números y muestras. El sonido necesita el sandbox. Un contenedor que no recibió el micrófono no puede usarlo, y uno sin `--gui` no puede abrir ventanas ni usar el portapapeles.
- Los módulos se cargan y descargan con `pactl load-module`: `module-null-sink`, `module-loopback`, `module-remap-sink`, `module-virtual-sink`, `module-combine-sink`, `module-null-source`, `module-remap-source`, `module-virtual-source`, `module-pipe-sink`, `module-pipe-source`, `module-native-protocol-unix` y `module-native-protocol-tcp`. Cada salida tiene una fuente de monitor. El monitor de la salida de Windows graba todo lo que Windows reproduce cuando el contenedor puede grabar, y solo el sonido del contenedor en los demás casos.
- La caché de muestras (`pactl upload-sample` y `play-sample`) y la memoria compartida entre cliente y servidor (POSIX y memfd) funcionan. También funcionan `module-echo-cancel` (un filtro adaptativo quita del micrófono lo que la salida reproduce), `module-ladspa-sink` (el plugin es código Linux de la imagen, ejecutado como un programa del contenedor con su biblioteca C, musl o glibc), `module-equalizer-sink` (ajustado por D-Bus como en PulseAudio, después de `load-module module-dbus-protocol`; `qpaeq` lo encuentra por `PULSE_DBUS_SERVER`, ya definido, o por `org.PulseAudio.ServerLookup1` en el bus de sesión, en cuanto los programas que usan el sonido tienen uno), `module-simple-protocol-tcp` y `-unix`, `parec --monitor-stream` y el aviso a un stream de que fue movido.

## Controladores de registro

`--log-driver`/`--log-opt` y `logging` de Compose aceptan los controladores de Docker con las mismas opciones y mensajes:

| Controlador | Destino del registro |
| --- | --- |
| `json-file` (predeterminado), `local` | `containers\<name>\log`, rotado por `max-size` y `max-file` |
| `none` | ninguno; `logs` se rechaza |
| `syslog` | `udp://`, `tcp://` o `tcp+tls://` (`syslog-tls-ca-cert`, `-cert`, `-key`, `-skip-verify`), RFC 3164 o 5424; `unix://` y `unixgram://` hacia un socket que un contenedor abrió en una carpeta o volumen compartido, indicado por su ruta en la máquina (`unix:///C:/datos/log.sock`) |
| `gelf` | `udp://` (comprimido, en fragmentos) o `tcp://` |
| `fluentd` | `tcp://` o `tls://`, o `unix://` (como en syslog), con modo asíncrono, confirmaciones y reintentos |
| `splunk` | el HTTP Event Collector, en formato `inline`, `json` o `raw` |
| `awslogs` | CloudWatch Logs; credenciales de las variables `AWS_*`, de `~/.aws/credentials`, del endpoint de contenedor o del rol de la instancia EC2, que también da la región |
| `journald`, `gcplogs`, `etwlogs` | el error que da Docker en un host Linux sin journal, sin credenciales de Google o sin el complemento |

Los controladores que envían el registro fuera guardan además una copia local para `logs` (dual logging): `cache-max-size` (20m), `cache-max-file` (5) y `cache-disabled`. `tag`, `labels`, `labels-regex`, `env`, `env-regex`, `mode=non-blocking` y `max-buffer-size` funcionan como en Docker. Un controlador que no alcanza su servidor impide que el contenedor arranque. TLS confía en las autoridades de Windows.

## Opciones globales de Compose

- `--ansi always|never|auto` y `--no-ansi` controlan el prefijo de color de los servicios en `up` y `logs` (un color por servicio, como hace Compose).
- `--compatibility` nombra los contenedores `<proyecto>_<servicio>_<n>`, como Compose v1.
- `--all-resources` también crea y lista las redes y los volúmenes que ningún servicio usa.
- Los servicios que no dependen unos de otros se inician y se detienen a la vez. `--parallel N` (o `COMPOSE_PARALLEL_LIMIT`) limita cuántas imágenes se descargan, y cuántos contenedores se inician o detienen, a la vez; por defecto no hay límite.
- `config --no-interpolate` deja `${VAR}` como está escrito; `--no-normalize` muestra los archivos combinados, sin normalizar; `--no-path-resolution` mantiene las rutas relativas; `--no-consistency` omite las comprobaciones de servicios, redes y volúmenes no definidos; `--resolve-image-digests` y `--lock-image-digests` fijan cada imagen al digest guardado al descargarla (una imagen construida localmente falla, como una imagen sin registro en Docker).

## Contenedores de otra versión

Después de una actualización, los contenedores que inició el Elfo anterior siguen ejecutándose con él, y la línea de comandos nueva funciona con ellos. `stop`, `kill`, `rm`, `restart`, `pause`, `unpause`, `exec`, `cp`, `diff`, `logs`, `inspect`, `port`, `ps`, `compose ps`, `compose stop` y `compose down` actúan como en cualquier otro contenedor.

Lo que necesita las estructuras que la otra versión guarda en la memoria se rechaza con un mensaje que termina en `another version of Elfo started it, restart it with this one`: `--pid container:x`, `--ipc container:x`, `--network container:x`, un volumen `tmpfs` que monta el contenedor y el `top` de un contenedor de la 0.2.4 o anterior. `stats` muestra `--` en `PIDS` con el mismo mensaje, y la API deja `pids_stats` vacío. `--pid host` y `--ipc host` se inician sin los contenedores de la otra versión y los nombran una vez en stderr. Los sockets Unix, por ruta o por nombre abstracto, no se encuentran entre versiones. `elfo restart` inicia el contenedor de nuevo con la versión nueva.

## API de Docker

`elfo api` sirve la Docker Engine API (versión 1.47), para que la CLI `docker`, `docker compose`, los SDK y los IDE funcionen con Elfo.

```powershell
elfo api
```

```powershell
docker -H npipe:////./pipe/elfo_engine ps
```

Sin `-H` escucha en el named pipe `npipe:////./pipe/elfo_engine`, que solo su usuario de Windows puede abrir. `-H` también acepta `tcp://127.0.0.1:2375` y `unix://<ruta>`, y se puede repetir. Una dirección TCP no tiene autenticación: quien la alcance controla Elfo. `DOCKER_HOST` apunta un cliente al servidor para todo un terminal.

`docker build`, `docker buildx build` y `docker compose build` funcionan con su configuración por defecto: la API sirve el servicio de control de BuildKit y la sesión del cliente (contexto, contextos con nombre, secretos, credenciales de registro y salidas `-o`). `DOCKER_BUILDKIT=0` sigue seleccionando el builder clásico. `docker buildx du`, `docker builder prune` y `docker buildx history` (`ls`, `inspect`, `logs`, `rm`) leen la misma caché y las últimas 50 compilaciones (`ELFO_HOME\buildhistory`).

`attach` por la API es igual que en la línea de comandos: el flujo tomado (hijack), con la salida de error aparte cuando no hay terminal, y el websocket (`/containers/{id}/attach/ws`), ambos con entrada, `detachKeys` y cuantos clientes a la vez se quiera. Como en Docker, por la API el fin de la entrada de un cliente termina también lo que recibe, salvo que el contenedor tenga terminal o que su entrada termine con la de ese cliente (`StdinOnce`).

El tamaño de ventana de una terminal sigue al cliente (`resize` de contenedores y execs), y el programa recibe `SIGWINCH`.

Un contenedor recibe el socket con `-v /var/run/docker.sock:/var/run/docker.sock`, `--use-api-socket` o `use_api_socket` en Compose; entonces Elfo le sirve la API, sin que `elfo api` esté en marcha. Como en Docker, ese contenedor controla las imágenes, los contenedores y los volúmenes, y puede montar cualquier carpeta que su usuario pueda leer.

## Comandos relacionados

`ps`, `inspect`, `top`, `stats`, `port`, `events`, `volume`, `network`, `system`, `version`, `info`, `images`, `tag`, `rmi`, `save`, `import`, `history`, `commit`, `login`, `logout`, `push`, `search`, `prune`, `image prune`, `builder prune` y `create` están todos implementados. `--format` acepta un subconjunto de las plantillas de Go (rutas de campos, `json`, `index`, `join`, `len`, `lower`, `upper`, `title`, `split`, comparaciones, `if`, `range`, `with` y el prefijo `table`).

`elfo version` y `elfo info` informan la plataforma como `linux/amd64`, el controlador de almacenamiento como `elfo-ram` y el aislamiento como `appcontainer`.
