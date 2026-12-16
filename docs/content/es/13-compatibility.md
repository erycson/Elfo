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
- Los límites de memoria, CPU, pids, ulimits, memoria compartida y tasa de E/S se aplican, y `update` los cambia con el contenedor en ejecución. El límite de memoria vale para todo el contenedor, con un OOM killer, y `--memory-swap` fija el total de RAM más swap. `mem_swappiness`, `mem_reservation` y los pesos de E/S de bloque se validan y se informan, pero no se imponen (véase [Aislamiento](isolation.md)).
- Capacidades, grupos, sysctls, `init`, IP y MAC fijas, modos de espacio de nombres, dispositivos y `--sig-proxy`: véase [Contenedores](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` y las opciones `config --no-*` funcionan como se describe en [Contenedores](containers.md).
- Las reservas de GPU (`deploy.resources.reservations.devices`, `gpus`) dan al contenedor la tarjeta (véase [Tarjeta gráfica](containers.md#tarjeta-gráfica)); `credential_spec` se rechaza como en Docker para contenedores Linux. `propagation`, `selinux` y `recursive` de un bind no cambian nada, como en un host sin SELinux ni submontajes.

## Aún diferente

- La API de Docker (`elfo api`) no tiene el servicio de BuildKit: `docker build` necesita `DOCKER_BUILDKIT=0`. Se rechaza `docker rename` de un contenedor en ejecución.
- El límite de memoria lo aplica el loader, no el kernel: comprueba cada 1 a 50 ms, más a menudo cerca del límite, así que el uso puede superarlo un instante.
- Las direcciones IPv6 de los contenedores (`--ip6`, `ipv6_address`) se muestran, pero no se enrutan.
- El build no reenvía el agente SSH, no genera atestaciones y guarda su caché solo en carpetas, no en un registro.
