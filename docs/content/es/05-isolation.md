---
title: Aislamiento
section: Conceptos
---

# Aislamiento

`elfo run <image>` puede ejecutar el invitado dentro de un AppContainer de Windows y un Job Object. Esta página explica las capas, lo que hacen realmente los límites y dónde es débil la frontera.

## Las capas

| Capa | Propósito |
| --- | --- |
| AppContainer | Un token de Windows de bajos privilegios. El invitado no puede abrir archivos, tuberías ni puntos de conexión de red que no se hayan concedido al AppContainer. |
| Job Object | Limita la memoria y la cantidad de procesos, y termina todos los procesos cuando el Job se cierra. |
| Permisos de volúmenes | Cada carpeta de volumen se concede a una capability que solo tienen los contenedores que la montan. Un intermediario en el proceso padre cubre lo que los permisos no pueden. |

### AppContainer

Un contenedor se ejecuta en un **AppContainer con menos privilegios** (LPAC): ni siquiera recibe lo que Windows abre a todo paquete de aplicación (archivos, claves del registro y objetos concedidos a `ALL APPLICATION PACKAGES`), solo lo que nombran sus propias capabilities. También tiene `registryRead`, que Windows necesita para abrir sockets en un LPAC.

`--isolation compat` (Compose: `isolation: compat`) ejecuta el contenedor en un AppContainer normal, para un caso en que el más estricto estorbe. Los contenedores con `--network none` siempre van así: Windows no abre ningún socket, ni siquiera loopback, en un LPAC sin capability de red.

El perfil se llama `elfo.guest`. El acceso a la red depende de la red del contenedor:

| Red | Capacidades del AppContainer |
| --- | --- |
| `bridge`, por defecto, `host` | `internetClient`, `internetClientServer`, `privateNetworkClientServer` |
| `internal` | `privateNetworkClientServer` |
| `none` | ninguna |

El proceso hijo en el entorno aislado se ejecuta desde una copia del ejecutable del cargador colocada en la carpeta del perfil del AppContainer (`elfo-<size>-<mtime hex>.exe`), porque el AppContainer debe poder leer el ejecutable. Además, cada ejecución obtiene una carpeta propia `exec-<pid>\tmp`, que se usa como `TEMP`, `TMP` y carpeta de control del hijo.

### Job Object

El Job usa estos límites: `JOB_OBJECT_LIMIT_PROCESS_MEMORY`, `JOB_OBJECT_LIMIT_ACTIVE_PROCESS`, `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, `JOB_OBJECT_LIMIT_AFFINITY` (`cpuset`) y el control de tasa de CPU (`cpus`, `cpu_shares`).

| Límite | Valor por defecto | Cómo cambiarlo |
| --- | --- | --- |
| Memoria | la mitad de la RAM, por proceso; un límite que pidas vale para todo el contenedor | `ELFO_LIMIT_MEMORY` (bytes) |
| Procesos | 256 | `ELFO_LIMIT_PROCESSES` |

`run <image>` los define a partir del manifiesto (`mem_limit`, `pids_limit`, las claves de CPU y `deploy.resources.limits`), y `update` los cambia con el contenedor en ejecución.

!!! note "El límite de memoria vale para todo el contenedor"
    Un límite que pidas (`-m`, `mem_limit`, `update`, `ELFO_LIMIT_MEMORY`) es un cgroup sobre todos los procesos del contenedor. El kernel de Windows mantiene su memoria física por debajo con límites estrictos de working set, así que nunca se supera; lo que no cabe va al archivo de paginación, hasta el swap de `--memory-swap` (tanto como el límite si no dices otra cosa, `-1` sin tope). Pasada la memoria más swap, el OOM killer mata el proceso de mayor badness, calculado como en Linux (la memoria que tocó, residente o en el swap, con la compartida, más las tablas de páginas, ajustado por `oom_score_adj`), que sale con 137, marca `OOMKilled` y emite el evento `oom`; con `--oom-kill-disable` queda suspendido hasta que `update` dé más memoria. La memoria que un programa mapea y no toca (pilas de hilos, arenas de un asignador) no cuenta, como en Linux: el límite de commit por proceso del Job nunca queda por debajo del predeterminado de la mitad de la RAM. Tampoco cuentan los archivos que el contenedor escribe en su propia raíz, ni siquiera mapeados: hacen el papel de archivos en disco, cuyas páginas Linux descarta en vez de matar a alguien por ellas. Lo que está en un `tmpfs` o en `/dev/shm` sí cuenta, como en Linux. Sin un límite pedido, solo se aplica ese.

### Volúmenes y el intermediario de archivos

La imagen y el manifiesto de Compose llegan al hijo mediante secciones de memoria heredadas (`ELFO_PACKAGE`). El sistema de archivos raíz del invitado se mantiene en la memoria del cargador, y lo que un contenedor cambia en él se guarda como capa escribible en su registro, así que `stop` y `start` lo conservan (véase [Contenedores](containers.md)). Los volúmenes son la forma de conservar datos tras `rm` o de compartirlos.

El invitado abre por sí mismo los archivos de sus volúmenes, a la velocidad de un programa nativo de Windows. Para ello, antes de que el contenedor arranque, Elfo añade una entrada heredable a los permisos de cada carpeta de volumen, para una capability de AppContainer derivada de esa carpeta (`rw` y `ro` tienen capabilities distintas), y pone en el token del contenedor solo las capabilities de los volúmenes que monta. Así un contenedor no alcanza los volúmenes de otro, y un volumen `:ro` es de solo lectura también para Windows. Las entradas permanecen en la carpeta; no permiten nada más, y `icacls <carpeta> /remove:g *<SID>` quita una. El primer montaje de una carpeta grande tarda más, porque Windows propaga la entrada a todo su contenido (unos 5 segundos por cada 100.000 archivos, una sola vez).

Un archivo o carpeta **movido** dentro de un volumen conserva los permisos que tenía. Cuando Windows rechaza al invitado, la petición va a un intermediario en el proceso padre por un canal de tubería (`ELFO_CHANNEL`): comprueba que la ruta sea absoluta, que no contenga `..` y que esté dentro de un volumen declarado, añade la entrada que falta (nunca a través de un enlace que salga del volumen) y responde. El siguiente acceso es directo. El intermediario también atiende volúmenes enteros donde no se puede añadir la entrada: sistemas de archivos sin permisos (FAT, exFAT, algunos recursos de red), carpetas cuyos permisos su usuario no puede cambiar y unidades completas, que no se tocan. Cada proceso invitado tiene su propio canal; tras `fork` se solicita uno nuevo. En el AppContainer predeterminado (con menos privilegios) Windows también rechaza los controles que leen y crean enlaces y hacen huecos en archivos; el broker los hace por el contenedor, así que un enlace en un volumen cuesta un mensaje a él.

## Límites de recursos y quién los aplica

| Ajuste | Efecto |
| --- | --- |
| `mem_limit`, `deploy.resources.limits.memory`, `-m`, `memswap_limit` | Cgroup de memoria de todo el contenedor: límite físico estricto, swap hasta `memswap_limit` menos el límite y después el OOM killer |
| `pids_limit`, `deploy.resources.limits.pids`, `--pids-limit` | Tareas (procesos e hilos), como el cgroup pids de Linux: `fork` y `pthread_create` reciben `EAGAIN` (`/sys/fs/cgroup/pids.*`). El Job también limita los procesos activos |
| `cpus`, `cpu_quota`/`cpu_period`, `cpu_percent`, `deploy.resources.limits.cpus` | Tope estricto de CPU en el Job. Sin `cpuset`, los procesos además se quedan en un grupo pequeño de procesadores de rendimiento (CPU Sets; `nproc` sigue mostrando los demás), para que los despertares no crucen toda la máquina |
| `cpu_shares` | Peso de CPU en el Job |
| `cpuset`, `cpu_count` | Afinidad de CPU en el Job. Los procesadores lógicos 0 y 1 son de Windows: un contenedor nunca se ejecuta en ellos (y una afinidad que los nombra los pierde), ni los cuenta: `nproc`, `/proc/cpuinfo`, `/proc/stat`, `/sys/devices/system/cpu/online` y `cpuset.cpus.effective` dan los procesadores en los que puede ejecutarse, con sus números reales, como en Docker con un cpuset. Un equipo con menos de cuatro los conserva todos |
| `ulimits`, `shm_size`, tasas de `blkio_config` | Los aplica el cargador: archivos abiertos, tamaño de archivo, procesos, tamaño de `/dev/shm`, tasa de E/S |
| `mem_reservation`, `mem_swappiness` | La reserva es un mínimo estricto de working set; swappiness fija la prioridad de memoria de las páginas |
| Peso y peso por dispositivo de `blkio_config`, `--blkio-weight`, `--blkio-weight-device` | Los contenedores que hacen E/S de disco a la vez lo reparten en proporción a sus pesos (100 sin peso), planificados por el cargador. Ven un solo disco, así que su entrada por dispositivo sustituye al peso |
| `cpuset_mems` | La memoria anónima se asigna en esos nodos NUMA; un nodo que la máquina no tiene se rechaza |
| `cpu_rt_*` | Se descartan con un aviso, como hace Docker en un host con cgroup v2 |
| `oom_kill_disable`, `oom_score_adj` | `oom_kill_disable` suspende en vez de matar; `oom_score_adj` se ve en `/proc` y pesa en la elección del proceso que se mata (-1000 nunca se elige) |
| `privileged`, `cap_add`, `cap_drop`, `security_opt`, `group_add`, `sysctls` | Simulados por el cargador (véase [Contenedores](containers.md)); nunca relajan el AppContainer |
| `pid`, `ipc` | `pid: host` y `container:x` comparten el espacio de PID (`/proc`, señales). Con `container:x`, los huérfanos pasan al primer proceso de `x`, que espera por ellos, y su fin termina los demás; `ipc: shareable`, `host` y `container:x` comparten IPC SysV, colas POSIX y `/dev/shm` |

## Modos de ELFO_SANDBOX

| Valor | Comportamiento |
| --- | --- |
| sin definir (o cualquier valor distinto de `0` y `1`) | Para `run <image>`: AppContainer más Job Object. Un `loader <program>` independiente no se aísla. |
| `1` | Solo Job Object, sin AppContainer. Para un programa independiente, el cargador se relanza a sí mismo como proceso hijo dentro del Job. |
| `0` | Sin ningún aislamiento. Para depuración. |

El proceso hijo se marca con la variable interna `ELFO_SANDBOX_CHILD=1`.

Los pasos `RUN` de un Dockerfile ejecutan `elfo run` con `ELFO_SANDBOX=0`. Las compilaciones de Docker se ejecutan como root, y la compilación necesita escribir en su sistema de archivos.

## Frontera de seguridad

Sé realista sobre lo que esto protege.

- El AppContainer, los permisos de los volúmenes y el intermediario restringen lo que el invitado puede alcanzar en el host: archivos fuera de los volúmenes y acceso a la red según la red del contenedor.
- El invitado y el cargador comparten un único proceso de Windows. El invitado puede ejecutar código nativo arbitrario, así que está tan contenido como lo permita el token del AppContainer que lo rodea. No hay frontera de máquina virtual. Reescribir cada `syscall` hace que los programas de Linux funcionen, y no es una barrera: un invitado hostil puede encontrar las funciones de Windows en su propia memoria y llamarlas.
- Las vulnerabilidades del kernel de Windows, o las debilidades del propio AppContainer, escapan al control de Elfo.
- La memoria física la limita el kernel de Windows; la suma con el swap la mide el cargador, así que la suma puede pasar el límite por un instante antes de que actúe el OOM killer. Mira cada 1 a 4 ms mientras el uso de memoria cambia y llega a mirar solo cada 40 ms mientras nada se mueve; un proceso también lo despierta, y lo espera, al terminar, en `execve`, al liberar un rango grande o después de que se escriban muchos datos en su memoria. Cuando el propio Windows niega memoria que un programa había mapeado, la página se vuelve a pedir después de que el OOM killer haga sitio: termina el proceso que llegó a lo que uno solo puede reservar o, con la máquina sin memoria, el de mayor badness. `memory.current`, `memory.peak` y `memory.swap.current` cuentan una vez cada página que los programas tocaron, residente o no, también con swap ilimitado (`--memory-swap -1`) y de un proceso terminado por una señal. Del cargador tienen sus datos en cada proceso (de 2 a 7 MB en un contenedor pequeño), como Linux cobra lo que el kernel guarda para un proceso; su código y las bibliotecas de Windows, que están en la memoria una sola vez para todos los contenedores, no se cobran. Tres cosas quedan fuera, porque Windows no las informa. Una página de memoria anónima compartida que solo tuvo ceros la descarta Windows cuando la saca de la memoria, así que no cuenta hasta que se vuelve a tocar (4 KB cada una; un programa que llena de ceros una memoria compartida mucho mayor que el límite parece usar poco más que el límite). La memoria que un proceso toca y devuelve entre dos miradas, en trozos de menos de 1 MB, puede faltar en el pico, en menos de 1 MB por trozo. Y lo que otros procesos escribieron en archivos de `tmpfs` o `/dev/shm` se informa en pasos de 4 MB, así que el swap puede ir atrasado hasta 4 MB por cada proceso que escribe. Un archivo disperso ahí cuenta 32 KB por cada lugar escrito (1/64 del paso de `ELFO_GROWS`), donde Linux cuenta 4. Los límites aplicados dentro del propio proceso del invitado (ulimits, tasa de E/S) no son una barrera contra código hostil.
- Un límite que Elfo no puso, de un Job de Windows que lo rodea (un servicio, un agente de compilación, un terminal con tope) o de una máquina sin memoria, vale como un cgroup padre en Linux: se aplica el más estricto. `free`, `/proc/meminfo` y `memory.max` muestran el límite del contenedor, y no el que lo rodea, también como en Linux. La memoria que Windows niega sigue prometida por un `mmap` con escritura, por pequeño que sea, y cuando se toca el OOM killer hace sitio, como en Linux; es `ENOMEM` para `brk` (`malloc` pide entonces a `mmap`) y para código, y `EAGAIN` para un hilo nuevo. Las pilas de los hilos toman de ese límite lo que tocan, y no su tamaño entero. Elfo difiere de Linux en un caso: con menos de un octavo de ese límite libre, una función cuyo marco tiene unos 64 KB o más, compilada sin sondeo de pila (`-fstack-clash-protection`), puede terminar el programa con `SIGSEGV` si su hilo nunca bajó tanto, porque Windows no tiene dónde avisar del fallo.
- No trates a Elfo como un entorno aislado para código hostil de la manera en que lo sería una VM. Úsalo para código que de otro modo ejecutarías en un contenedor normal, y deja `ELFO_SANDBOX` en su valor por defecto para `run`.
- `exec` funciona solo con contenedores en ejecución. `cp`, `diff`, `export` y `commit` también funcionan con los detenidos: la capa escribible se guarda en el registro del contenedor y `start` la devuelve.
