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
elfo build <rootfs> <compose.yml> -o <image.tar>
```

Esta forma se usa cuando hay exactamente dos argumentos sueltos. La carpeta se convierte en el sistema de archivos de la imagen. El archivo Compose aporta el punto de entrada o el comando (se requiere uno). El comando imprime `[loader] image <output>: <n> entries`.

## Construir desde un Dockerfile

```powershell
elfo build [OPTIONS] <context>
```

El Dockerfile es `Dockerfile` o `dockerfile` dentro del contexto; `-f -` lo lee desde la entrada estándar. Sin `-t` ni `-o`, la imagen queda sin nombre (`<none>`), como en Docker. Una compilación exitosa imprime `writing image sha256:<id>` y `naming to <name>`.

Contextos: una carpeta, un archivo tar, `-` (un tar por la entrada estándar), un tarball http(s) o una URL de git (requiere `git` en el `PATH`; se admite `#ref:subdir`).

### Opciones

| Opción | Significado |
| --- | --- |
| `-t, --tag` | Asigna un nombre a la imagen |
| `-f, --file` | Ruta del Dockerfile |
| `-o, --output` | `type=local` (también una carpeta sola: los archivos), `type=tar` (los archivos en un tar; `-` es la salida estándar), `type=oci` y `type=docker` con `dest=` (la imagen en un tar), `type=image` y `type=registry` (`name=`, `push=true`), `type=cacheonly` |
| `--target` | Etapa de compilación en la que detenerse |
| `--build-arg` | Argumento de compilación. Un valor vacío lee el entorno del host. |
| `--label` | Agrega una etiqueta |
| `--platform` | Solo se aceptan las variantes `linux/amd64`; las demás son un error |
| `--secret` | `id=`, `src=` o `source=`, `env=` |
| `--ssh id[=pipe\|clave,...]` | El agente SSH de `RUN --mount=type=ssh`: su named pipe; sin él, `SSH_AUTH_SOCK` o el agente OpenSSH de Windows. Los archivos de clave (RSA, ECDSA o Ed25519, sin frase de paso, como en Docker) los sirve un agente propio de la compilación |
| `--build-context name=value` | Un contexto con nombre: una carpeta, un repositorio git o URL de tarball, `docker-image://ref` u `oci-layout://carpeta[:tag][@digest]` |
| `--allow` | `security.insecure` (`RUN --security=insecure` se ejecuta con privilegios), `device` (`RUN --device`, ver [Dispositivos CDI](08-containers.md#dispositivos-cdi)) y `network.host` |
| `--iidfile` | Escribe el ID de la imagen en un archivo |
| `--no-cache`, `--no-cache-filter etapa` | Ejecutan de nuevo todos los `RUN`, o los de las etapas indicadas |
| `--check`, `--call=check\|outline\|targets` | Las comprobaciones de build de BuildKit (los mismos nombres de regla y `# check=skip=...;error=true`), los argumentos, secretos y agentes del objetivo, o las etapas, sin construir; un build lista las advertencias al final |
| `--cache-from`, `--cache-to` | `type=registry` (`ref=`), `type=local` (`src=`, `dest=`, un OCI image layout), `type=s3` (`bucket=`, `region=`, `endpoint_url=`), `type=azblob` (`account_url=`, `secret_access_key=`), `type=gha` (dentro de GitHub Actions), `type=inline` (también `--build-arg BUILDKIT_INLINE_CACHE=1`); `mode=max`, `tag=`, `ignore-error=true` |
| `--provenance`, `--sbom`, `--attest` | Atestaciones en el índice de la imagen, como las hace BuildKit: procedencia SLSA (`mode=min` por defecto en una imagen guardada o enviada, `mode=max`, `version=v0.2`) y el SBOM de una imagen de escáner (`docker/buildkit-syft-scanner`, o `generator=`); una salida `local` recibe `provenance.json` y `sbom.spdx.json` |
| `--network`, `--add-host`, `--shm-size`, `--ulimit` | Se aplican a cada `RUN`; `RUN --network=none` también |
| `--pull`, `-q`, `--push`, `--progress` | Igual que en Docker |

Las opciones de memoria y CPU (`-m`, `--cpu-*`, `--cpuset-*`) se ignoran en silencio, como hace BuildKit, igual que `--cgroup-parent`, `--isolation`, `--security-opt`, `--squash`, `--compress` y `--builder`.

### Caché de compilación

Lo que cambia cada `RUN`, `COPY`, `ADD`, `WORKDIR` y `VOLUME` se guarda en `ELFO_HOME\buildcache` y se reutiliza mientras todo lo anterior sea igual: la imagen base, las instrucciones, el contenido de los archivos copiados, los argumentos de compilación y las opciones de `run`; un paso reutilizado aparece como `CACHED`. Los secretos no forman parte, como en Docker. La imagen tiene la edad del último paso ejecutado: una compilación que sale entera de la caché da la misma imagen, y `--no-cache` una más nueva. `builder prune` (`--filter until=24h`, `--filter id=`, `--filter type=`, `--keep-storage 1GB`) y `system prune` la eliminan, y `system df` muestra su tamaño.

La misma caché viaja con `--cache-to` y `--cache-from`: a un registro, a una carpeta, a S3 o Azure Blob, o dentro de la imagen (`inline`). Como en Docker, `mode=min` (el predeterminado) lleva los pasos cuya capa está en la imagen y `mode=max` todos. El formato y las claves son los de BuildKit, así que la caché escrita por uno la usa el otro. Para ello, una compilación con una de estas cachés genera sus pasos con el frontend de Dockerfile `docker/dockerfile:1.29.0`, descargado una vez, como con una línea `# syntax=`. `ELFO_CACHE_FRONTEND` indica otro, y `off` mantiene el constructor de Elfo y un formato de caché propio, que es también lo que ocurre cuando la imagen no se puede descargar. Un paso cuya clave no se puede derivar con exactitud se ejecuta de nuevo y no se exporta (ver [compatibilidad](13-compatibility.md)).

### Instrucciones admitidas

`FROM` (con etapas y `--platform`), `ARG`, `ENV`, `WORKDIR`, `USER`, `CMD`, `ENTRYPOINT`, `SHELL`, `RUN` (incluido `--mount` para secretos y heredocs), `COPY` y `ADD` (con `--chown`, `--chmod`, `--link`, `--exclude`, `--parents`; `ADD` acepta URL y fuentes git), `HEALTHCHECK`, `EXPOSE`, `LABEL`, `VOLUME`, `STOPSIGNAL`, `MAINTAINER` y `ONBUILD`.

Una instrucción desconocida detiene la compilación con `unknown instruction: X`. `FROM scratch` funciona, y las demás imágenes base se toman del almacén o se descargan.

`RUN` ejecuta `elfo run <image>` para la etapa actual con `ELFO_SANDBOX=0`, porque la compilación actúa como root. Un paso termina con su primer proceso, como en Docker: lo que dejó en segundo plano se mata, y un paso cuyo proceso muere hace fallar la compilación con su código de salida.

!!! note "Capas"
    Cada instrucción que cambia el sistema de archivos genera una capa, como en Docker. Solo se construyen las etapas que el objetivo necesita. `RUN --mount` admite los tipos `bind`, `cache` (conservado entre builds, con `sharing`), `secret` (también `env=`, `required`, `mode`, `uid`, `gid`), `ssh` (también `required`, `mode`, `uid`, `gid`) y `tmpfs`.

    Una línea `# syntax=` (o el argumento de compilación `BUILDKIT_SYNTAX`) con otro frontend funciona como en BuildKit: la imagen se ejecuta como contenedor, llama a la API de gateway (`moby.buildkit.v1.frontend.LLBBridge`) por la entrada y salida estándar, y lo que pide en LLB se resuelve aquí: imágenes, carpetas del cliente, fuentes git y HTTP, comandos con sus montajes, acciones de archivo, merges, diffs, definiciones anidadas y los contenedores que inicia para ejecutar procesos (`NewContainer`, `ExecProcess`, con secretos en variables, terminales y su redimensionamiento). Eso incluye el frontend de Dockerfile de Docker (`# syntax=docker/dockerfile:1`, `:1-labs`): la imagen se descarga una vez y se ejecuta; un Dockerfile sin esa línea lo compila el constructor de Elfo.

### .dockerignore

Se admite `.dockerignore`, incluidas las negaciones y `**`. Un `COPY` cuyo origen está ignorado falla con un error que indica que `.dockerignore` lo ignora.

## Ejecutar una imagen

```powershell
elfo run <image> [-f compose.yml] [args...]
elfo run -f compose.yml [args...]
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
| `load [-i archivo] [-t nombre] [-q]` | Carga un tar. Los nombres vienen de `RepoTags` o de la anotación OCI `ref.name`, o de `-t`; una imagen sin ninguno queda sin etiqueta e imprime `Loaded image ID: sha256:<id>`. |
| `save`, `import`, `tag`, `rmi`, `history`, `commit`, `images`, `image inspect`, `image prune` | Igual que en Docker; `save` escribe el archivo de Docker 25 (un layout de imagen OCI con `manifest.json`) |
| `login`, `logout` | Las credenciales se guardan en `ELFO_HOME\auth.json` (`auths` en base64). Los alias de Docker Hub se asignan a `registry-1.docker.io`. |
| `search` | Consulta Docker Hub. `ELFO_HUB` reemplaza la URL base (lo usan las pruebas). |

Una imagen sin nombre (`<none>`) la dejan un `build`, `load`, `import` o `commit` sin nombre, y un nombre que pasa a otra imagen; `images -f dangling=true` las lista, se ejecutan y se eliminan por ID, e `image prune` borra las que ningún contenedor usa (`-a`: toda imagen que ningún contenedor usa).

`builder prune` elimina la [caché de compilación](#caché-de-compilación).
