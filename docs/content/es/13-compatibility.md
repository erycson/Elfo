---
title: Compatibilidad con Docker
section: Referencia
---

# Compatibilidad con Docker

Elfo sigue el comportamiento de Docker. Esta página lista lo que ya es igual y lo que aún difiere porque Windows no tiene equivalente.

## Se comporta como Docker

- `run` en primer plano escribe el log del contenedor.
- `pull` imprime la salida de Docker y conserva el digest del registry (`RepoDigests`).
- Los volúmenes anónimos son volúmenes reales: aparecen en `volume ls`, sobreviven a `rm` y se eliminan con `rm -v` o `--rm`.
- Los límites de CPU (`--cpus`, `--cpu-period/--cpu-quota`, `--cpu-shares`, `--cpuset-cpus` y, en Compose, `cpus`, `cpu_percent`, `cpu_shares`, `cpuset`) se aplican mediante el Job Object.
- `run` (con opciones) y `create` descargan una imagen que falta, `logs --since/--until` filtran por la hora de escritura y `update` también funciona con contenedores creados por Compose.
- Pseudoterminales (`/dev/ptmx`), uso compartido de `pid` e `ipc` entre contenedores y una capa escribible que sobrevive a `stop`.

## También como Docker

- `-P` publica los puertos expuestos de la imagen, y se respetan los puertos UDP y `host_ip`.
- Los límites de memoria, CPU, pids, ulimits, memoria compartida y tasa de E/S se aplican, y `update` los cambia con el contenedor en ejecución. El límite de memoria es un cgroup de todo el contenedor, mantenido por el kernel de Windows, con swap (`--memory-swap`), OOM killer y `--oom-kill-disable`. `mem_reservation` y `mem_swappiness` actúan como mínimo de working set y prioridad de memoria, y los pesos de E/S de bloque son proporciones entre contenedores (véase [Aislamiento](isolation.md)).
- Capacidades, grupos, sysctls, `init`, IP y MAC fijas, modos de espacio de nombres, dispositivos y `--sig-proxy`: véase [Contenedores](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` y las opciones `config --no-*` funcionan como se describe en [Contenedores](containers.md).
- Las reservas de GPU (`deploy.resources.reservations.devices`, `gpus`) dan al contenedor la tarjeta (véase [Tarjeta gráfica](containers.md#tarjeta-gráfica)); `credential_spec` se rechaza como en Docker para contenedores Linux. `propagation`, `selinux` y `recursive` de un bind no cambian nada, como en un host sin SELinux ni submontajes.

## Aún diferente

- La memoria más swap cuenta las páginas con contenido y los datos de todo `read`. Una página que el programa llena de ceros con sus propias instrucciones (`memset` en memoria nueva) la devuelve Windows si la pagina antes de que el loader mire, y entonces no se cuenta.
- La caché del build es la de BuildKit (registro, local, inline, S3, Azure Blob, GitHub Actions). Los pasos sobre una imagen base que solo Elfo tiene (construida y no enviada) quedan en caché solo para Elfo.
- Las redes `macvlan` e `ipvlan` no alcanzan la red física: una MAC separada o una dirección nueva en la tarjeta requiere un controlador o derechos de administrador.
- Los programas de Windows no alcanzan un puerto SCTP.
- NFS con Kerberos: solo los enctypes AES; las credenciales son los archivos de `ELFO_HOME` (sin `rpc.gssd`, keyring del kernel ni cachés en directorio, PKINIT o FAST, ni referrals: el realm sale de `[domain_realm]` o `default_realm`); los tickets no se renuevan, así que la caché de un usuario hay que volver a crearla cuando caduca.
- Un archivo de un volumen NFS o un dispositivo de sonido pasado a otro contenedor por `SCM_RIGHTS` lo atiende el contenedor que lo envió: cuando este termina, las operaciones sobre él fallan con `EIO`. Un descriptor de mezclador o de MIDI recibido necesita el dispositivo de sonido en el contenedor que lo recibe.
- [Hooks de CDI](08-containers.md#hooks-de-cdi): un hook Linux se ejecuta dentro del contenedor y no en el host, uno de Windows trabaja sobre una copia del rootfs y `poststop` no ve el rootfs.
- Cada proceso tiene su propia copia de un conjunto epoll, después de `fork` y cuando lo recibe por `SCM_RIGHTS`: un `epoll_ctl` posterior en un proceso no lo ven los demás. Una copia recibida mantiene abiertos los archivos que observa hasta que se cierra.
- Los programas CUDA construidos sobre `libcudart`, incluido PyTorch, necesitan una imagen glibc y un host con WSL.
- Vulkan y OpenGL no llegan a la tarjeta en un programa ejecutado después de un `fork` cuando el proceso padre ya la había usado (OpenGL se ejecuta en la CPU): el controlador de Windows no sobrevive a la copia. Lo mismo ocurre con CUDA en imágenes sin glibc o en hosts sin WSL.
