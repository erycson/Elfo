---
title: Compatibilidad con Docker
section: Referencia
---

# Compatibilidad con Docker

Elfo sigue el comportamiento de Docker. Esta página lista lo que ya es igual y lo que aún difiere porque Windows no tiene equivalente.

## Se comporta como Docker

- `run` en primer plano es un cliente del contenedor y escribe su log. `attach`, `start -ai` y las teclas para desacoplarse (`ctrl-p,ctrl-q`) funcionan, y el contenedor sigue cuando su cliente desaparece.
- `--network container:x` y `--pid container:x`, y los estados de salida 125, 126 y 127 de un `run` que falla.
- Los permisos de los archivos se comprueban para los usuarios que no sean root y para root sin `CAP_DAC_OVERRIDE`.
- `pull` imprime la salida de Docker y conserva el digest del registry (`RepoDigests`).
- Los volúmenes anónimos son volúmenes reales: aparecen en `volume ls`, sobreviven a `rm` y se eliminan con `rm -v` o `--rm`.
- Los límites de CPU (`--cpus`, `--cpu-period/--cpu-quota`, `--cpu-shares`, `--cpuset-cpus` y, en Compose, `cpus`, `cpu_percent`, `cpu_shares`, `cpuset`) se aplican mediante el Job Object.
- `run` (con opciones) y `create` descargan una imagen que falta, `logs --since/--until` filtran por la hora de escritura y `update` también funciona con contenedores creados por Compose.
- Pseudoterminales (`/dev/ptmx`), uso compartido de `pid` e `ipc` entre contenedores y una capa escribible que sobrevive a `stop`.

## También como Docker

- La caché de build es la de BuildKit (registry, local, inline, S3, Azure Blob, GitHub Actions). Una imagen base que solo existe en esta máquina no tiene digest de registry, así que, como con Docker, los pasos sobre ella solo se reutilizan donde existe esa misma imagen.
- `-P` publica los puertos expuestos de la imagen, y se respetan los puertos UDP y `host_ip`.
- Los límites de memoria, CPU, pids, ulimits, memoria compartida y tasa de E/S se aplican, y `update` los cambia con el contenedor en ejecución. El límite de memoria es un cgroup de todo el contenedor, mantenido por el kernel de Windows, con swap (`--memory-swap`), OOM killer y `--oom-kill-disable`. `mem_reservation` y `mem_swappiness` actúan como mínimo de working set y prioridad de memoria, y los pesos de E/S de bloque son proporciones entre contenedores (véase [Aislamiento](isolation.md)).
- Capacidades, grupos, sysctls, `init`, IP y MAC fijas, modos de espacio de nombres, dispositivos y `--sig-proxy`: véase [Contenedores](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` y las opciones `config --no-*` funcionan como se describe en [Contenedores](containers.md).
- Las reservas de GPU (`deploy.resources.reservations.devices`, `gpus`) dan al contenedor la tarjeta (véase [Tarjeta gráfica](containers.md#tarjeta-gráfica)); `credential_spec` se rechaza como en Docker para contenedores Linux. `propagation`, `selinux` y `recursive` de un bind no cambian nada, como en un host sin SELinux ni submontajes.

## Aún diferente

- Las redes `macvlan` e `ipvlan` no alcanzan la red física: una MAC separada o una dirección nueva en la tarjeta requiere un controlador o derechos de administrador. Docker Desktop para Windows tampoco admite `macvlan`.
- Los programas de Windows no alcanzan un puerto SCTP: Windows no tiene SCTP.
- NFS con Kerberos: las credenciales son los archivos en `ELFO_HOME` (`krb5.keytab` y `krb5cc_<uid>`); no hay `rpc.gssd`, así que no se consulta ningún keyring del kernel ni colección en directorio del host, y de las identidades PKINIT, las tarjetas inteligentes (`PKCS11:`) no se leen, pues el contenedor no tiene lector. No se pide la armadura FAST, como tampoco la pide `rpc.gssd`; un ticket obtenido con `kinit -T` se usa desde la caché.
- Un archivo de un volumen NFS o un dispositivo de sonido pasado a otro contenedor por `SCM_RIGHTS` lo atiende el contenedor que lo envió: cuando este termina, las operaciones sobre él fallan con `EIO`. Un descriptor de mezclador o de MIDI recibido necesita el dispositivo de sonido en el contenedor que lo recibe.
- [Hooks de CDI](08-containers.md#hooks-de-cdi): un hook Linux se ejecuta dentro del contenedor y no en el host, uno de Windows trabaja sobre una copia del rootfs y `poststop` también ve una copia.
- Los programas CUDA construidos sobre `libcudart`, incluido PyTorch, necesitan una imagen glibc y un host con WSL.
- Vulkan y OpenGL no llegan a la tarjeta en un programa ejecutado después de un `fork` cuando el proceso padre ya la había usado (OpenGL se ejecuta en la CPU): el controlador de Windows no sobrevive a la copia. Lo mismo ocurre con CUDA en imágenes sin glibc o en hosts sin WSL.
- `ptrace` se adjunta a hilos, los detiene y los suelta (`PTRACE_TRACEME`, `ATTACH`, `SEIZE`, `INTERRUPT`, `LISTEN`, `CONT`, `DETACH`, `KILL`) e informa de sus señales a quien los rastrea; los registros (también los extendidos) y la memoria de un hilo detenido se pueden leer y escribir, con el código tal como lo tiene el programa. Se detiene en los dos extremos de cada llamada al sistema y deja que quien rastrea las cambie (`SYSCALL`, `SYSEMU`, `GET_SYSCALL_INFO`). La ejecución paso a paso, los puntos de interrupción y los registros de depuración (puntos de interrupción y de observación del procesador) también funcionan. También los eventos de `SETOPTIONS`, con los hilos nuevos y los hijos trazados desde que nacen (`strace -f`). No hay `PTRACE_O_TRACESECCOMP`, `PTRACE_SINGLEBLOCK` ni paradas de los demás hilos en `exit_group`, y el hijo de `vfork` no retiene a su padre. `process_vm_readv` y `/proc/<pid>` funcionan, con los mismos permisos que en Linux.
