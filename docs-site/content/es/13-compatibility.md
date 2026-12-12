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

## También como Docker

- Los límites de memoria, CPU, pids, ulimits, memoria compartida, swap, OOM y E/S de bloque se aplican, y `update` los cambia con el contenedor en ejecución.
- Capacidades, grupos, sysctls, `init`, IP y MAC fijas, modos de espacio de nombres, dispositivos y `--sig-proxy`: véase [Contenedores](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` y las opciones `config --no-*` funcionan como se describe en [Contenedores](containers.md).

## Aún diferente (y por qué)

- `volume update` no tiene sentido (`[n/a]`).
- `-P` no publica automáticamente los puertos de la imagen.
- `pid: host` y compartir IPC con el host u otro contenedor no tienen efecto: los procesos de Windows no son procesos Linux.
- `use_api_socket` no tiene efecto: no existe un socket de la API de Docker.
- `--parallel` nunca inicia servicios a la vez; el resultado es el mismo que en Docker, solo que tarda más en arrancar.
