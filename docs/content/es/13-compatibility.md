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
- Los límites de memoria, CPU, pids, ulimits, memoria compartida y tasa de E/S se aplican, y `update` los cambia con el contenedor en ejecución. El límite de memoria es un cgroup de todo el contenedor, mantenido por el kernel de Windows, con swap (`--memory-swap`), OOM killer y `--oom-kill-disable`. `mem_reservation`, `mem_swappiness` y el peso de E/S de bloque actúan como mínimo de working set, prioridad de memoria y clase de prioridad de E/S (véase [Aislamiento](isolation.md)).
- Capacidades, grupos, sysctls, `init`, IP y MAC fijas, modos de espacio de nombres, dispositivos y `--sig-proxy`: véase [Contenedores](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` y las opciones `config --no-*` funcionan como se describe en [Contenedores](containers.md).
- Las reservas de GPU (`deploy.resources.reservations.devices`, `gpus`) dan al contenedor la tarjeta (véase [Tarjeta gráfica](containers.md#tarjeta-gráfica)); `credential_spec` se rechaza como en Docker para contenedores Linux. `propagation`, `selinux` y `recursive` de un bind no cambian nada, como en un host sin SELinux ni submontajes.

## Aún diferente

- La API de Docker (`elfo api`) no tiene el servicio de BuildKit: `docker build` necesita `DOCKER_BUILDKIT=0`. Se rechaza `docker rename` de un contenedor en ejecución.
- La memoria más swap cuenta las páginas con contenido y los datos de todo `read`. Una página que el programa llena de ceros con sus propias instrucciones (`memset` en memoria nueva) la devuelve Windows si la pagina antes de que el loader mire, y entonces no se cuenta.
- Los pesos de E/S de bloque son clases de prioridad, no proporciones.
- Un volumen `type: tmpfs` no se comparte entre contenedores que se ejecutan a la vez, y los volúmenes `type: nfs` no se admiten: Windows solo tiene cliente NFS como característica opcional que exige un administrador.
- Las direcciones IPv6 de los contenedores (`--ip6`, `ipv6_address`) se muestran, pero no se enrutan.
- El build no reenvía el agente SSH, no genera atestaciones y guarda su caché solo en carpetas, no en un registro.
