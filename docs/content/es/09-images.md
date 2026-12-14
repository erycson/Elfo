---
title: Imágenes
section: Guías
---

# Imágenes

Una imagen de Elfo es un tar OCI o de `docker save`. Esta página cubre cómo construir, almacenar, mover y ejecutar imágenes.

## El almacén

Las imágenes viven en `ELFO_HOME\images` como `<name:tag>.tar`. A los nombres sin etiqueta se les asigna `:latest`. Cada tar tiene un archivo `.name` y un archivo `.meta` que guarda en caché el ID y el tamaño de la imagen, de modo que el listado es rápido. Al ejecutar una imagen se crea además `<name:tag>.flat`, una copia con las capas descomprimidas, que los contenedores mapean.

## Construir desde un sistema de archivos raíz

```powershell
loader build <rootfs> <compose.yml> -o <image.tar>
```

Esta forma se usa cuando hay exactamente dos argumentos sueltos. La carpeta se convierte en el sistema de archivos de la imagen. El archivo Compose aporta el punto de entrada o el comando (se requiere uno). El comando imprime `[loader] image <output>: <n> entries`.

## Construir desde un Dockerfile

```powershell
loader build [OPTIONS] <context>
```

El Dockerfile es `Dockerfile` o `dockerfile` dentro del contexto; `-f -` lo lee desde la entrada estándar. Necesitas `-t name` o `-o output`; de lo contrario, el comando falla con "build needs -t name or -o output". Una compilación exitosa imprime `writing image sha256:<id>` y `naming to <name>`.

Contextos: una carpeta, un archivo tar, `-` (un tar por la entrada estándar), un tarball http(s) o una URL de git (requiere `git` en el `PATH`; se admite `#ref:subdir`).

### Opciones

| Opción | Significado |
| --- | --- |
| `-t, --tag` | Asigna un nombre a la imagen |
| `-f, --file` | Ruta del Dockerfile |
| `-o, --output` | Salida; tipos `tar`, `oci`, `local`, `docker`, `image` |
| `--target` | Etapa de compilación en la que detenerse |
| `--build-arg` | Argumento de compilación. Un valor vacío lee el entorno del host. |
| `--label` | Agrega una etiqueta |
| `--platform` | Solo se aceptan las variantes `linux/amd64`; las demás son un error |
| `--secret` | `id=`, `src=` o `source=`, `env=` |
| `--build-context name=path` | Contextos con nombre adicionales |
| `--iidfile` | Escribe el ID de la imagen en un archivo |
| `--no-cache`, `--pull`, `-q`, `--push`, `--progress` | Igual que en Docker |

Se aceptan con una advertencia y se ignoran: `--network`, `--add-host`, `--ssh`, `--cache-from`, `--cache-to`, `--shm-size`, `--ulimit`, `-m`, `--memory-swap`, `--cpu-*`, `--cpuset-*`, `--cgroup-parent`, `--isolation`, `--security-opt`, `--squash`, `--compress`, `--provenance`, `--sbom`, `--attest`, `--builder`, `--call` y `--no-cache-filter`.

### Instrucciones admitidas

`FROM` (con etapas y `--platform`), `ARG`, `ENV`, `WORKDIR`, `USER`, `CMD`, `ENTRYPOINT`, `SHELL`, `RUN` (incluido `--mount` para secretos y heredocs), `COPY` y `ADD` (con `--chown`, `--chmod`, `--link`, `--exclude`, `--parents`; `ADD` acepta URL y fuentes git), `HEALTHCHECK`, `EXPOSE`, `LABEL`, `VOLUME`, `STOPSIGNAL`, `MAINTAINER` y `ONBUILD`.

Una instrucción desconocida detiene la compilación con `unknown instruction: X`. `FROM scratch` funciona, y las demás imágenes base se toman del almacén o se descargan.

`RUN` ejecuta `loader run <image>` para la etapa actual con `ELFO_SANDBOX=0`, porque la compilación actúa como root.

!!! note "Una sola capa"
    El sistema de archivos de cada etapa se mantiene en memoria. El resultado es siempre una imagen de una sola capa.

### .dockerignore

Se admite `.dockerignore`, incluidas las negaciones y `**`. Un `COPY` cuyo origen está ignorado falla con un error que indica que `.dockerignore` lo ignora.

## Ejecutar una imagen

```powershell
loader run <image> [-f compose.yml] [args...]
loader run -f compose.yml [args...]
```

Una ruta de archivo existente se usa tal cual; de lo contrario, el nombre se busca en el almacén. `run` y `create` descargan una imagen que falta (`--pull missing` por defecto); con `-f` se aplica el `pull_policy` del archivo Compose. Si la imagen no define `Entrypoint` ni `Cmd` y no pasas argumentos, el comando falla.

`run` lee imágenes OCI de varias capas y de `docker save` (incluidas las distroless), aplica los whiteouts `.wh.*` y descomprime capas gzip y zstd.

### Configuración efectiva

Elfo lee solo estos campos de la configuración de la imagen: `Entrypoint`, `Cmd`, `Env`, `WorkingDir`, `User`, `Healthcheck`, `Volumes`, `StopSignal` y `ExposedPorts` (lo usa `-P`). Los límites provienen de Compose o de las opciones de `run`.

Compose prevalece sobre la imagen:

- Si Compose define un `entrypoint`, el `Cmd` de la imagen se descarta.
- Si Compose no define ninguno, se usan los valores de la imagen.
- El entorno empieza con las variables de la imagen, y los valores de Compose las reemplazan.

Las advertencias encontradas al construir el manifiesto se imprimen como `[loader] warning: ...`.

## Mover imágenes

| Comando | Comportamiento |
| --- | --- |
| `pull NAME[:TAG\|@DIGEST]` | Descarga mediante WinHTTP de Windows (TLS y proxy provienen de Windows). Elige el manifiesto `linux/amd64` de un índice, verifica el SHA-256 de cada blob e imprime la salida de Docker, que termina con las líneas `Digest:` y `Status:`. Con `-q` imprime solo la referencia. |
| `push NAME[:TAG]` | Envía a un registro. `-a` envía todas las etiquetas de un repositorio. |
| `load [-i file] [-t name] [-q]` | Carga un tar. Los nombres provienen de `RepoTags` o de la anotación OCI `ref.name`, o de `-t`. Sin ningún nombre, falla: "the image carries no name: use load <tar> -t name[:tag]". |
| `save`, `import`, `tag`, `rmi`, `history`, `commit`, `images`, `image inspect`, `image prune` | Igual que en Docker |
| `login`, `logout` | Las credenciales se guardan en `ELFO_HOME\auth.json` (`auths` en base64). Los alias de Docker Hub se asignan a `registry-1.docker.io`. |
| `search` | Consulta Docker Hub. `ELFO_HUB` reemplaza la URL base (lo usan las pruebas). |

`builder prune` imprime `Total:	0B`, porque no hay caché de compilación.
