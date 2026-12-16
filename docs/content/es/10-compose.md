---
title: Compose
section: Guías
---

# Compose

`elfo compose` implementa la línea de comandos de Docker Compose y el formato de archivo de Compose. Esta página cubre cómo Elfo lee los archivos, cómo nombra los recursos y qué agrega o rechaza.

## Uso

```powershell
elfo compose [-f FILE]... [-p NAME] [--env-file F] [--profile P] [--project-directory D] [--dry-run] COMMAND
```

`elfo compose --help` lista los comandos, y `elfo compose COMMAND --help`, las opciones de cada uno.

Comandos: `up`, `down`, `ps`, `logs`, `exec`, `run`, `config`, `ls`, `start`, `stop`, `restart`, `kill`, `rm`, `pause`, `unpause`, `top`, `port`, `events`, `images`, `cp`, `create`, `wait`, `version`, `build`, `pull`, `push`, `scale`, `watch`, `attach`, `commit`, `export`, `stats`, `volumes`.

Opciones globales que reciben un valor: `-f/--file`, `-p/--project-name`, `--env-file`, `--profile`, `--project-directory`, `--ansi`, `--progress`, `--parallel`. Interruptores: `--dry-run`, `--compatibility`, `--all-resources`, `--verbose`, `--no-ansi`. `--ansi` colorea el prefijo del servicio en `up` y `logs`, `--compatibility` nombra los contenedores con `_`, `--parallel` limita cuántas imágenes se descargan a la vez y `--all-resources` incluye las redes y volúmenes sin uso (véase [Contenedores](containers.md)). Una opción desconocida falla con `unknown flag: X`.

## Búsqueda de archivos

Sin `-f`, Elfo busca en la carpeta actual y en sus carpetas padre `compose.yaml`, `compose.yml`, `docker-compose.yaml` o `docker-compose.yml`, además de un archivo de anulación (`compose.override.*` o `docker-compose.override.*`).

| Variable | Significado |
| --- | --- |
| `COMPOSE_FILE` | Lista de archivos. El separador es `COMPOSE_PATH_SEPARATOR`, por defecto `;`. |
| `COMPOSE_ENV_FILES` | Archivos env |
| `COMPOSE_DISABLE_ENV_FILE` | `1` o `true` desactiva el `.env` por defecto |
| `COMPOSE_PROFILES` | Perfiles activos |
| `COMPOSE_PROJECT_NAME` | Nombre del proyecto |

## Nombre del proyecto

En orden de precedencia: `-p`, `COMPOSE_PROJECT_NAME`, el `name:` de nivel superior y, por último, un nombre derivado de la carpeta (en minúsculas, conservando `a-z`, `0-9`, `-` y `_`, y quitando los `-` o `_` iniciales; `elfo` si no queda nada). Un nombre válido empieza con una letra minúscula o un dígito y contiene solo letras minúsculas, dígitos, `-` y `_`.

Los recursos se nombran como en Docker: contenedores `<project>-<service>-<n>`, redes `<project>_<name>` (por defecto `<project>_default`), volúmenes `<project>_<name>`. Se establecen las etiquetas estándar `com.docker.compose.*` (`project`, `service`, `container-number`, `config-hash`, `oneoff`, `project.working_dir`, `project.config_files`, `version`, `depends_on`). Un servicio cuyo hash de configuración cambió se vuelve a crear.

## Claves de extensión de Elfo

| Clave | Dónde | Significado |
| --- | --- | --- |
| `cache` | Volumen bind en forma larga | Caché de escritura diferida; consulta [Almacenamiento](storage.md#la-extensión-de-caché) |
| `x-elfo-index`, `x-elfo-project` | Servicio (interna) | Índice de red y proyecto, definidos por `run` y Compose |
| `x-elfo-gui` | Servicio | Ventanas para programas gráficos; véase [Contenedores](containers.md#programas-gráficos) |
| `x-elfo-warnings` | Servicio (interna) | Transporta las advertencias de `run` |

Las demás claves `x-*` se ignoran.

## Rigor

Una clave que Elfo no maneja se rechaza con un error. Nunca se ignora en silencio. El `version` de nivel superior se ignora. Cualquier otra clave de nivel superior desconocida es un error.

La mayoría de las claves de la especificación de Compose se comportan como en Docker, simuladas por el cargador donde Windows no tiene equivalente (véase [Aislamiento](isolation.md) y [Contenedores](containers.md)). Las que aún no tienen efecto imprimen una advertencia (véanse también las otras reglas más abajo):

| Clave | Motivo |
| --- | --- |
| Un `logging.driver` remoto (`syslog`, `fluentd`, ...) | Se usa `json-file` en su lugar |
| `build.ssh`, `build.provenance`, `build.sbom` | Sin reenvío de agente SSH ni atestaciones |

Otras reglas:

- `init: true` ejecuta el programa como pid 2 bajo `docker-init`.
- `platform` debe ser `linux/amd64` o `linux/x86_64`.
- Un `logging.driver` desconocido es un error.
- Los `driver_opts` de una red de servicio no tienen efecto.
- `working_dir` debe ser absoluta.
- `pids_limit: -1` significa sin límite; de lo contrario, un entero positivo.
- Como en Compose, `uid`, `gid` y `mode` de secrets y configs se aplican a los creados de `content` o `environment`, no a un `file`.
- `deploy` respeta `replicas`, `resources.limits` (memoria, pids y cpus) y `restart_policy`. Las claves exclusivas de Swarm se ignoran.
- Las opciones de volumen `bind.propagation`, `bind.selinux` y `bind.recursive` se aceptan y no cambian nada. Con `volume.nocopy`, un volumen vacío no recibe el contenido de la imagen. `bind.create_host_path: false` falla si la ruta no existe.
- `pull_policy` acepta `always`, `never`, `missing`, `if_not_present`, `build`, `daily`, `weekly` y `every_*`.

## Servicios provider y modelos

Un servicio con `provider` no ejecuta un contenedor: `up` y `create` llaman al plugin de Docker `docker-<type>` (o un programa `<type>` en el `PATH`) como `compose --project-name=<nombre> up --clave=valor <servicio>`, y `down` llama a su `down`. Las variables que responde con `setenv` llegan a los servicios que dependen de él como `<SERVICIO>_<NOMBRE>`, y las de `rawsetenv` con su propio nombre.

Los `models` de nivel superior usan Docker Model Runner (el plugin `docker model`): el modelo se descarga y se configura (`context_size`, `runtime_flags`), y cada servicio que lo lista recibe `<MODELO>_MODEL` y `<MODELO>_URL` (o `model_var` y `endpoint_var`). La URL es la que informa `docker model status --json`; un contenedor todavía no alcanza programas que escuchan en el host Windows, así que un runner allí no puede llamarse desde dentro.

## depends_on y hooks

`depends_on` admite `service_started`, `service_healthy` y `service_completed_successfully`, además de `required`. Los ciclos y los servicios no definidos o desactivados son errores. Los hooks `post_start` y `pre_stop` se admiten.

## Perfiles

Un servicio con `profiles` se ejecuta solo cuando hay un perfil activo: mediante `--profile`, `COMPOSE_PROFILES` o nombrando el servicio en la línea de comandos.

## develop.watch

`compose watch`, o `up --watch` (`-w`), vigila las rutas del `develop.watch` de cada servicio y aplica la acción de la regla.

| Clave | Significado |
| --- | --- |
| `action` | `sync`, `rebuild`, `restart`, `sync+restart` o `sync+exec` |
| `path` | Ruta vigilada |
| `target` | Ruta absoluta en el contenedor. Obligatoria para las acciones `sync`. |
| `ignore`, `include` | Globs relativos a la ruta vigilada |
| `initial_sync` | Sincroniza una vez al inicio |
| `exec` | Comando, obligatorio para `sync+exec` |

El vigilante sondea cada 500 ms, comparando la hora de modificación y el tamaño, y no sigue enlaces simbólicos. Si ningún servicio seleccionado tiene reglas `develop.watch`, `watch` falla con "none of the selected services is configured for watch (develop.watch)". Al iniciar imprime "watch enabled".

## Sesión de ejemplo

```powershell
elfo compose -f compose.yml -p proj up -d
elfo compose -f compose.yml -p proj ps
elfo compose -f compose.yml -p proj logs
elfo compose -f compose.yml -p proj down
```

Para ver las diferencias con Docker Compose que no se cubren aquí, consulta [Compatibilidad](compatibility.md).
