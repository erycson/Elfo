---
title: Desarrollo
section: Referencia
---

# Desarrollo

## Compilar, probar y verificar con lint

```powershell
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
```

`cargo clippy --all-targets -- -D warnings` debe pasar antes de un commit. Las pruebas que necesitan binarios de Alpine se omiten cuando faltan los binarios (consulta [Instalación](install.md#fixtures-de-prueba)).

Algunos archivos fuente usan finales de línea CRLF. Conserva los finales de línea de cada archivo cuando lo edites con un script.

## Pruebas

Las pruebas unitarias viven junto al código. Las pruebas de integración viven en `tests\`; ejecutan el binario real de `elfo` (`env!("CARGO_BIN_EXE_elfo")`) contra los fixtures y definen `ELFO_HOME` como una carpeta temporal. Los ayudantes compartidos están en `tests\common\mod.rs`: `fixture`, `run_loader` y `describe`.

Los archivos de prueba cubren las áreas principales: `busybox`, `busybox_dyn`, `musl`, `nolibc`, `php`, `python`, `jit`, `junction`, `threads`, `signals`, `processes`, `tmpfork`, `pid`, `pty`, `terminal`, `run_flags`, `files`, `links`, `permissions`, `locks`, `fifo`, `inotify`, `sysv`, `scm`, `cache`, `cache_stores`, `cache_buildkit`, `overlay`, `chroot`, `network`, `network_if`, `ports`, `sandbox`, `image`, `images`, `registry`, `engine`, `compose`, `compose_keys`, `compose_project`, `health`, `resources`, `stores`, `proclinks`, `small_syscalls`, `personality`, `forkmany`, `forkcrowd`, `filerace`, `renames`, `ptrace`, `attach`, `memory_charge`, `commit_limit`, `jobs` y `cut`.

## Fixtures

| Carpeta | Contenido |
| --- | --- |
| `fixtures\musl` | Programas en C compilados de forma estática contra musl |
| `fixtures\nolibc` | Programas en C independientes |
| `fixtures\alpine`, `alpine-dyn` | BusyBox (estático y dinámico) de Alpine v3.21 |
| `fixtures\alpine-php`, `alpine-py` | PHP 8.3 y Python 3.12 con sus dependencias |

`fixtures\build.ps1` compila los programas en C con `python -m ziglang cc` para `x86_64-linux-musl`. Los archivos de Alpine descargados no se incluyen en el repositorio.

## Estructura del repositorio

Una línea por módulo en `src\`.

| Módulo | Propósito |
| --- | --- |
| `afd` | Espera de sockets mediante el AFD poll de NTDLL |
| `alu` | Operaciones enteras x86 con banderas, para la emulación con prefijo `fs` |
| `api`, `api/*` | Servidor de la Docker Engine API |
| `attach` | Los clientes de la entrada y la salida de un contenedor: `attach`, `run -t`, `start -a` y la API |
| `build_cache` | Resultados de `RUN` por clave de contenido, claves y registros de caché de BuildKit, destinos de `--cache-to`/`--cache-from` y limpieza |
| `builder` | Opciones, contextos y salidas de `docker build` |
| `caps` | Capacidades Linux del contenedor |
| `cli` | Traduce las opciones de `docker run` y `create` a un archivo Compose |
| `compose` | Analiza un manifiesto de Compose de un solo servicio |
| `containers` | Registros, nombres e ids de contenedores |
| `cred` | Comprobaciones de usuario, grupo y permisos del invitado |
| `dockerfile` | Motor de compilación de Dockerfile |
| `elf`, `elf_image` | Cabeceras ELF; mapeo de los segmentos `PT_LOAD` |
| `engine` | Comandos de contenedor (`stop`, `kill`, `logs`, ...) |
| `exec` | `execve` dentro del mismo proceso |
| `files`, `files/*` | Tabla de descriptores de archivo; cache, disk, etc, fifo, inotify, locks, meta, netlink, objects, ops, overlay, permissions, pipe, pty, scm_rights, sigio, socket, wait |
| `fsemu` | Emulación de instrucciones con prefijo `fs` |
| `futex` | Colas de espera de futex |
| `health` | Comprobaciones de salud, políticas de reinicio y supervisor |
| `heap` | Memoria del propio cargador, con una reserva para cuando Windows no da más |
| `hostfs` | Acceso al disco del host e intermediario de archivos |
| `acl` | Los permisos que permiten al invitado abrir sus propios volúmenes |
| `image` | Lectura, construcción y ejecución de imágenes OCI |
| `images` | Comandos de imágenes sobre el almacén |
| `ipcns` | Espacios de IPC compartidos |
| `json` | Soporte mínimo de JSON |
| `layer` | Capa escribible que sobrevive al proceso del contenedor |
| `limits` | Límites de recursos sin cgroups |
| `loader` | Secuencia de carga y entorno del invitado |
| `main` | Despacho de argumentos |
| `mem` | Acceso a la memoria del invitado |
| `mm` | Administrador de memoria del invitado |
| `neighbors` | Vistas entre procesos para el truncamiento |
| `netns` | Un contenedor en el espacio de red de otro |
| `oom` | OOM killer de un contenedor |
| `pidns` | Espacios de PID compartidos |
| `ports` | Asignación de puertos y direcciones virtuales |
| `process` | `fork`, `clone`, wait y exit |
| `procfs` | `/proc` virtual |
| `procs` | Ayudantes del árbol de procesos del contenedor |
| `ptrace`, `ptrace/*` | `ptrace` y quién puede mirar dentro de otro proceso |
| `top` | Los procesos de un contenedor como los muestra `ps`, para `top` |
| `project` | Comandos de Compose |
| `ram`, `ram/*` | Archivos en RAM (common, cursor, holder, space) |
| `registry` | Pull, push, autenticación y búsqueda con WinHTTP |
| `regs` | Registros del contexto de CPU |
| `requests` | El canal de control de `exec`, `cp` y `diff` |
| `resolve` | Carga de proyectos de Compose |
| `resources` | Volúmenes, redes, comandos de sistema y eventos |
| `rewrite` | Demostración de qué es código y parcheo de `syscall` |
| `sandbox` | Job Object y AppContainer |
| `salvage` | La capa escribible de un contenedor cuyo cargador se terminó a la fuerza |
| `scans` | Caché de resultados de desensamblado en memoria compartida |
| `section` | Secciones de NT |
| `sha256` | SHA-256 mediante BCrypt |
| `shape` | El formato de lo que comparten en memoria compilaciones distintas |
| `signals`, `signals/*` | Señales, entrega y relojes |
| `sites` | Tabla de sitios reescritos |
| `stack` | Pila inicial del invitado |
| `status` | Registro de los contenedores en ejecución |
| `store` | Almacén `ELFO_HOME` |
| `sys/*` | Tabla de syscalls: `aio`, `fs`, `info`, `io`, `misc`, `network`, `proc`, `wait` |
| `sysv` | IPC SysV |
| `tar` | Lectura y escritura de tar |
| `template` | Subconjunto de plantillas de Go para `--format` |
| `threads` | Hilos del invitado |
| `trace` | Registro de `LOADER_TRACE` |
| `tree` | Tabla del árbol de procesos |
| `tty` | Terminal simulado (`-t`) y disciplina de línea |
| `veh` | Manejador de excepciones vectorizado |
| `yaml` | Tipo de valor YAML sobre `saphyr` |

Otras carpetas: `docs\` genera este sitio; `examples\` tiene un programa de ejemplo.

## Reglas de diseño

- Simular internamente lo que Windows no tiene (mmap, `/proc`, fork, señales); dejar que la RAM controle la simulación.
- Preferir NTDLL (llamadas `Nt*`, declaradas a mano) cuando rinde mejor que la capa Win32.
- Enviar las operaciones 1:1 directamente a Windows.
- Terminar cada paso con una prueba, una pasada de clippy y un commit.

### Memoria compartida entre procesos

Los contenedores de dos versiones de Elfo pueden ejecutarse a la vez. Lo que encuentran en la memoria compartida se comprueba al compilar Elfo (`src\shape.rs`):

- Declare toda estructura que va a una sección con nombre, o a la memoria de los contenedores, con `shared!(T { campos })` justo después de ella, y añada las constantes que definen el formato (`shared!(T { campos } SLOTS, GRAIN)`). Eso da a la estructura un número, `SHAPE`, que cambia con los campos, su orden, sus tipos y sus posiciones. Un campo olvidado no compila. Lo que un módulo guarda en la memoria de los contenedores también figura en su `KEPT`.
- Una sección se crea y se abre con un `Name`. `Name::shaped` pone el número en el nombre, así que dos versiones con estructuras distintas tienen cada una su sección. No hay número de versión que subir a mano. Solo cuando un campo pasa a significar otra cosa con el mismo tipo, suba el `MEANING` que está junto a la estructura.
- Las tablas que coordinan todas las versiones de la máquina (bloqueos de archivo, puertos, direcciones) conservan un solo nombre: `Name::fixed`, con el número escrito por `fixed!(T = 0x…)`. Un cambio hace fallar la compilación. El formato nuevo necesita entonces un nombre propio y una regla para convivir con las versiones que solo conocen el antiguo.

## Commits y releases

Los mensajes de commit siguen [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/) (`tipo(ámbito): descripción`; `!` o un pie `BREAKING CHANGE:` marca un cambio incompatible) y las versiones siguen [SemVer](https://semver.org/). Mientras la versión empiece por `0`, Elfo es alfa y los releases se marcan como pre-release.

El release lo hace GitHub Actions (`.github/workflows/release.yml`) cuando se sube una tag `v*`: ejecuta la comprobación de formato, clippy y las pruebas en Windows, compila con `scripts/release.ps1` y publica `elfo.exe`, el zip, las sumas SHA-256 y unas notas generadas a partir de los commits desde la tag anterior. La tag debe coincidir con la versión de `Cargo.toml`.

```powershell
# 1. define la versión en Cargo.toml y después:
cargo update --workspace
git commit -am "chore(release): v0.2.0"
git tag v0.2.0
git push origin main v0.2.0
```

La suite completa también se ejecuta en GitHub Actions con cada push a `main` (`.github/workflows/ci.yml`), en el Windows que compila los releases; es solo información, y una tag no espera por ella. Ejecute la suite en su máquina antes de la tag: una tag cuya compilación falla se queda sin release, y la corrección llega en la versión siguiente.

Ejecutar el workflow a mano (Actions → release → Run workflow) hace todo menos publicar, y `.\scripts\release.ps1` genera los mismos archivos en local en `target\dist`.

## Sitio de documentación

`docs\build.py` genera el sitio a partir de `docs\content\<lang>\NN-slug.md`. Requiere `python -m pip install markdown`. Cada página empieza con un bloque de front matter (`title`, `section`), y el prefijo numérico define el orden.
