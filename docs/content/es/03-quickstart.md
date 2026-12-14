---
title: Guía rápida
section: Primeros pasos
---

# Guía rápida

Esta página supone que compilaste `loader.exe` y descargaste el fixture de BusyBox estático (consulta [Instalación](install.md)). Los comandos son de PowerShell.

## 1. Ejecutar un binario estático

`loader <program> [args...]` carga un archivo ELF y lo ejecuta. El nombre de un subcomando como `run` o `build` solo se reconoce cuando el primer argumento no es un archivo existente.

```powershell
loader fixtures\alpine\busybox echo hi world
```

En este modo independiente, la raíz del invitado es la carpeta del programa (o `ELFO_ROOT`), y los archivos que el programa escribe van al disco real. Si defines `ELFO_TMPFS=/tmp`, `/tmp` se mantiene en RAM. Consulta [Almacenamiento](storage.md).

## 2. Construir una imagen a partir de un sistema de archivos raíz

Se puede construir una imagen a partir de una carpeta (el rootfs) más un pequeño archivo Compose que indica el punto de entrada.

```powershell
# rootfs\bin\busybox is the static busybox
@'
services:
  app:
    entrypoint: /bin/busybox
'@ | Set-Content build.yml

loader build rootfs build.yml -o app.tar
```

El comando imprime una línea como `[loader] image app.tar: <n> entries`. Ejecútala:

```powershell
@'
services:
  app:
    image: app.tar
'@ | Set-Content run.yml

loader run app.tar -f run.yml sh -c "echo hello; exit 3"
```

El código de salida del invitado se convierte en el código de salida de `loader` (aquí, 3).

## 3. Construir desde un Dockerfile

Un Dockerfile puede empezar con `FROM scratch`:

```dockerfile
FROM scratch
COPY busybox /bin/busybox
ENTRYPOINT ["/bin/busybox"]
```

Constrúyelo, dándole un nombre en el almacén local, y ejecútalo como un contenedor de Docker:

```powershell
loader build -t bb .\context
loader run --name a -e X=42 bb sh -c 'echo v=$X; exit 3'
loader ps -a
loader logs a
loader inspect -f "{{.State.ExitCode}}" a
loader wait a
loader rm a
```

`run` y `create` descargan una imagen que falta, como Docker (`--pull missing` por defecto; también `always` y `never`). Las formas con `-f compose.yml` también descargan la imagen que falta y siguen el `pull_policy` del archivo.

## 4. Levantar un proyecto de Compose

```powershell
loader compose -f compose.yml -p proj up -d
loader compose -f compose.yml -p proj ps
loader compose -f compose.yml -p proj logs
loader compose -f compose.yml -p proj down
```

Con un servicio llamado `db`, `ps` muestra un contenedor llamado `proj-db-1` con el estado `Up`. Los servicios de la misma red del proyecto se alcanzan entre sí por nombre. Consulta [Compose](compose.md) y [Redes](networking.md).

## Próximos pasos

- [Cómo funciona](how-it-works.md) explica qué ocurre cuando se ejecuta el binario.
- [Aislamiento](isolation.md) explica a qué puede acceder un contenedor.
- [Configuración](configuration.md) enumera todas las variables de entorno.
