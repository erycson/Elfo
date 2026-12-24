---
title: Visión general
section: Primeros pasos
---

# Visión general

Elfo es un cargador escrito en Rust que ejecuta binarios ELF de Linux x86-64 sin modificar directamente en Windows. No hay máquina virtual, ni kernel de Linux, ni WSL. El binario se mapea en el propio proceso del cargador, sus instrucciones `syscall` se interceptan y cada llamada se traduce en una operación de Windows.

Sobre el cargador, Elfo ejecuta programas como contenedores ligeros e imita la CLI de Docker y Docker Compose. Puedes construir una imagen a partir de un Dockerfile, ejecutarla, publicar puertos, montar volúmenes y levantar un proyecto de Compose, todo en un host Windows común y corriente.

## Qué es Elfo

- Un traductor de syscalls. El código del invitado se ejecuta de forma nativa en la CPU; solo se emulan las llamadas al sistema.
- Un simulador de lo que Windows no tiene: `mmap`, `/proc`, `fork`, señales, permisos Unix, pseudoterminales, IPC SysV, FIFO, inotify y más.
- Un entorno de ejecución de contenedores para una sola máquina Windows. El aislamiento usa un AppContainer y un Job Object (consulta [Aislamiento](isolation.md)).
- Una herramienta de línea de comandos con la forma de Docker: `elfo run`, `elfo build`, `elfo ps`, `elfo compose up` y el resto.

## Qué no es Elfo

- No es un kernel de Linux. No hay espacios de nombres del kernel, ni cgroups, ni dispositivos reales: Elfo simula lo que el programa ve de ellos (capacidades, `/sys/fs/cgroup`, `/dev`). Las pocas opciones sin equivalente están en [Compatibilidad](compatibility.md).
- No es un hipervisor. Solo ejecuta binarios de Linux x86-64, en un host Windows x86-64.
- No convierte programas. El invitado es el archivo ELF original.
- No es un daemon. Los comandos son subcomandos propios del cargador; `elfo api` sirve la API de Docker Engine cuando un cliente la necesita (vea [Contenedores](containers.md#api-de-docker)).

Consulta [Compatibilidad](compatibility.md) para ver la lista detallada de funciones.

## Cuándo usarlo

Elfo es adecuado cuando quieres ejecutar programas de espacio de usuario de Linux o imágenes de contenedor en Windows con poca sobrecarga y sin instalar una VM ni un subsistema de Linux. También es útil como banco de pruebas: los archivos del invitado pueden vivir en RAM, y el invitado ve un entorno totalmente simulado.

No es adecuado para programas que necesitan funciones reales del kernel: dispositivos en bruto, espacios de nombres del kernel, contabilidad de cgroups, módulos del kernel o red con privilegios.

## Funciones principales

| Área | Qué ofrece Elfo |
| --- | --- |
| Ejecución | ELF x86-64 estáticos y dinámicos (musl y glibc), PIE, intérpretes `PT_INTERP`, `execve`, hilos, `fork`/`vfork`/`clone` |
| Memoria | `mmap` simulado (privado con copia en escritura, compartido con escritura diferida), archivos respaldados por RAM |
| Archivos | Disco real por defecto, sistema de archivos en RAM opcional, `/proc`, `/dev` y `/etc/hosts` virtuales, permisos Unix |
| Procesos | Árbol de procesos, señales, temporizadores, IPC SysV, futexes, tuberías, FIFO, pseudoterminales, `inotify`, `eventfd`, `timerfd` |
| Red | Sockets Winsock, puertos visibles para el invitado, direcciones de las subredes (IPv4 e IPv6), DNS integrado, redes cerradas |
| Contenedores | Registro, logs, eventos, políticas de reinicio, comprobaciones de salud, `exec`, `cp`, `diff`, `commit` |
| Imágenes | Compilación desde Dockerfile, compilación desde rootfs, imágenes OCI y `docker save`, pull y push |
| Compose | Proyectos, redes, volúmenes, perfiles, `depends_on`, `develop.watch` |
| Aislamiento | AppContainer, límites del Job Object, acceso a los volúmenes mediante permisos de Windows |

## Comparación con WSL2 y Docker Desktop

| | Elfo | WSL2 | Docker Desktop |
| --- | --- | --- | --- |
| Kernel de Linux | Ninguno (syscalls traducidas) | Kernel real en una VM ligera | Kernel real en una VM |
| Sobrecarga de memoria | Solo el proceso del cargador | Una VM con su propia memoria | Una VM con su propia memoria |
| Funciones del kernel (espacios de nombres, cgroups, dispositivos) | No | Sí | Sí |
| Límites de recursos | CPU y cantidad de procesos mediante un Job Object; memoria, de todo el contenedor, mediante el OOM killer del cargador; ulimits, tamaño de `/dev/shm` y tasa de E/S en el cargador | cgroups | cgroups |
| Aislamiento | AppContainer y Job Object | Frontera de la VM | Frontera de la VM |
| Cobertura de syscalls | Parcial: lo que Elfo implementa | Completa | Completa |
| API de Docker Engine | Con `elfo api`, sin daemon | No por sí solo | Sí |

La contrapartida, con honestidad: Elfo arranca rápido y no necesita VM, pero implementa solo una parte de la superficie de llamadas al sistema de Linux, y su aislamiento es más débil que la frontera de una máquina virtual. Un programa que use una syscall que Elfo no implementa fallará.

!!! note "Estado"
    La hoja de ruta del proyecto está cerrada: todos los pasos planeados se terminaron. El historial está en el repositorio git. La cobertura de las funciones de Docker se registra en [Compatibilidad](compatibility.md).

## Próximos pasos

- [Instala](install.md) Elfo.
- Sigue la [Guía rápida](quickstart.md).
- Lee [Cómo funciona](how-it-works.md) para entender el diseño.
