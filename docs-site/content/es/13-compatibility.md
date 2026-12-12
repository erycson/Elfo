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

## Aún diferente (y por qué)

- `cp`, `exec`, `diff`, `commit`, `top`, `attach` requieren un contenedor en ejecución: uno detenido no tiene capa escribible en disco.
- `exec -i` lee todo stdin antes de iniciar el comando; `exec -t` se ignora (no hay dispositivo de terminal).
- Las redes comparten una tabla de puertos publicados; UDP y `host_ip` no se distinguen.
- `volume update` no tiene sentido (`[n/a]`).
- Los límites de memoria son por proceso. Las demás claves de cgroup (blkio, devices, namespaces, IP fijas) no tienen equivalente en Windows y se aceptan con una advertencia.
- `--parallel`, `--ansi`, `--compatibility`, `--all-resources` se aceptan; la salida siempre es simple.
- `config --no-interpolate`, `--no-normalize`, `--no-path-resolution`, `--no-consistency`, `--resolve-image-digests` se aceptan con una advertencia: el modelo siempre se resuelve.
