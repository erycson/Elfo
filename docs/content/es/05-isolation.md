---
title: Aislamiento
section: Conceptos
---

# Aislamiento

`loader run <image>` puede ejecutar el invitado dentro de un AppContainer de Windows y un Job Object. Esta página explica las capas, lo que hacen realmente los límites y dónde es débil la frontera.

## Las capas

| Capa | Propósito |
| --- | --- |
| AppContainer | Un token de Windows de bajos privilegios. El invitado no puede abrir archivos, tuberías ni puntos de conexión de red que no se hayan concedido al AppContainer. |
| Job Object | Limita la memoria y la cantidad de procesos, y termina todos los procesos cuando el Job se cierra. |
| Intermediario de archivos | El proceso padre abre rutas del host en nombre del invitado, pero solo dentro de las raíces de volumen declaradas. |

### AppContainer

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
| Memoria | la mitad de la RAM | `ELFO_LIMIT_MEMORY` (bytes) |
| Procesos | 256 | `ELFO_LIMIT_PROCESSES` |

`run <image>` los define a partir del manifiesto (`mem_limit`, `pids_limit`, las claves de CPU y `deploy.resources.limits`), y `update` los cambia con el contenedor en ejecución.

!!! note "El límite de memoria es por proceso"
    `JOB_OBJECT_LIMIT_PROCESS_MEMORY` limita cada proceso, no el Job completo. Un contenedor con muchos procesos puede usar en total más que el límite. Elfo no tiene un tope de memoria para todo el Job.

### Intermediario de archivos

La imagen y el manifiesto de Compose llegan al hijo mediante secciones de memoria heredadas (`ELFO_PACKAGE`). El sistema de archivos raíz del invitado se mantiene en la memoria del cargador, por lo que las escrituras en él desaparecen cuando el contenedor termina. La persistencia requiere un volumen.

Para los volúmenes, el hijo envía solicitudes por un canal de tubería (`ELFO_CHANNEL`). El padre comprueba que la ruta sea absoluta, que no contenga `..` y que esté dentro de una raíz declarada; luego la abre y devuelve el identificador con `DuplicateHandle`. Para los enlaces, comprueba además que el destino permanezca dentro de una raíz. No se modifica ninguna ACL del host. Las raíces del intermediario son las carpetas del host de los volúmenes, los volúmenes anónimos en `containers\<name>\anon` y las carpetas padre de los logs de caché. Cada proceso invitado tiene su propio canal; tras `fork` se solicita uno nuevo.

## Límites de recursos y quién los aplica

| Ajuste | Efecto |
| --- | --- |
| `mem_limit`, `deploy.resources.limits.memory`, `-m` | Límite del Job, por proceso. `memswap_limit` lo aumenta (Windows reserva RAM y swap juntos); `-1` lo quita |
| `pids_limit`, `deploy.resources.limits.pids`, `--pids-limit` | Límite del Job para procesos activos |
| `cpus`, `cpu_quota`/`cpu_period`, `cpu_percent`, `deploy.resources.limits.cpus` | Tope estricto de CPU en el Job |
| `cpu_shares` | Peso de CPU en el Job |
| `cpuset`, `cpu_count` | Afinidad de CPU en el Job |
| `ulimits`, `shm_size`, tasas de `blkio_config` | Los aplica el cargador: archivos abiertos, tamaño de archivo, procesos, tamaño de `/dev/shm`, tasa de E/S |
| Pesos de `blkio_config`, `mem_swappiness`, `mem_reservation`, `oom_*`, `cpu_rt_*`, `cpuset_mems` | Se validan como en Docker y el invitado los ve; Windows no impone nada |
| `privileged`, `cap_add`, `cap_drop`, `security_opt`, `group_add`, `sysctls` | Simulados por el cargador (véase [Contenedores](containers.md)); nunca relajan el AppContainer |
| `pid: host`, IPC compartido con el host u otro contenedor | Advertencia, sin efecto |

## Modos de ELFO_SANDBOX

| Valor | Comportamiento |
| --- | --- |
| sin definir (o cualquier valor distinto de `0` y `1`) | Para `run <image>`: AppContainer más Job Object. Un `loader <program>` independiente no se aísla. |
| `1` | Solo Job Object, sin AppContainer. Para un programa independiente, el cargador se relanza a sí mismo como proceso hijo dentro del Job. |
| `0` | Sin ningún aislamiento. Para depuración. |

El proceso hijo se marca con la variable interna `ELFO_SANDBOX_CHILD=1`.

Los pasos `RUN` de un Dockerfile ejecutan `loader run` con `ELFO_SANDBOX=0`. Las compilaciones de Docker se ejecutan como root, y la compilación necesita escribir en su sistema de archivos.

## Frontera de seguridad

Sé realista sobre lo que esto protege.

- El AppContainer y el intermediario restringen lo que el invitado puede alcanzar en el host: archivos fuera de los volúmenes y acceso a la red según la red del contenedor.
- El invitado y el cargador comparten un único proceso de Windows. El invitado puede ejecutar código nativo arbitrario, así que está tan contenido como lo permita el token del AppContainer que lo rodea. No hay frontera de máquina virtual.
- Las vulnerabilidades del kernel de Windows, o las debilidades del propio AppContainer, escapan al control de Elfo.
- El límite de memoria es por proceso. Los límites que aplica el cargador (ulimits, tasa de E/S) viven en el propio proceso del invitado, así que no son una barrera contra código hostil.
- No trates a Elfo como un entorno aislado para código hostil de la manera en que lo sería una VM. Úsalo para código que de otro modo ejecutarías en un contenedor normal, y deja `ELFO_SANDBOX` en su valor por defecto para `run`.
- `exec` funciona solo con contenedores en ejecución. `cp`, `diff`, `export` y `commit` también funcionan con los detenidos: la capa escribible se guarda en el registro del contenedor y `start` la devuelve.
