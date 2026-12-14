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

## Aún diferente

- `use_api_socket` no tiene efecto: no existe un socket de la API de Docker.
- `--parallel` solo limita la descarga de imágenes: los servicios se inician uno tras otro.
- El límite de memoria se comprueba cada 10 a 50 ms en lugar de hacerlo el kernel, así que el uso puede superarlo un instante.
- `volumes.bind.propagation`/`selinux`/`recursive` se aceptan y no cambian nada.
- `uid`/`gid`/`mode` de secrets y configs y los `driver_opts` de red no se aplican, y `network connect --ip` y opciones similares no tienen efecto.
- `deploy.restart_policy.delay`/`window` y las reservas de dispositivos no se aplican.
- El build no tiene caché e ignora las opciones de BuildKit, red y recursos.
- `credential_spec` se rechaza.
