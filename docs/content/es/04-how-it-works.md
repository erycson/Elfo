---
title: Cómo funciona
section: Conceptos
---

# Cómo funciona

Esta página describe lo que hace Elfo entre `loader program` y la primera instrucción del invitado, y cómo sigue funcionando después.

## Panorama general

```text
  Linux ELF file
       |
       v
  +-----------+   +-----------+   +----------+   +-------------+
  | mm / files|-->| ELF image |-->| rewrite  |-->| stack, VEH, |--> guest code
  | /proc     |   | (+ interp)|   | syscalls |   | entry       |    (native CPU)
  +-----------+   +-----------+   +----------+   +-------------+
                                                       |
        guest executes `syscall`  ---->  int3 / jmp stub
                                                       |
                                                       v
                                         vectored exception handler
                                                       |
                                                       v
                                      sys::* (syscall table) -> Windows
```

El invitado se ejecuta en el mismo proceso de Windows que el cargador. Los punteros de Linux son punteros reales en ese proceso, así que leer la memoria del invitado no requiere copias.

## Secuencia de carga

`loader.rs` realiza estos pasos en orden:

1. Inicia el administrador de memoria (`mm`).
2. Inicia la capa de archivos y `/proc`.
3. Mapea la imagen ELF, además de su intérprete cuando el archivo tiene `PT_INTERP`. Los intérpretes como `ld-musl` se leen desde la raíz del invitado.
4. Reescribe el código ejecutable.
5. Establece las protecciones de página.
6. Instala el manejador de excepciones vectorizado (VEH).
7. Construye la pila inicial: `argc`, `argv`, `envp` y el vector auxiliar.
8. Salta al punto de entrada.

Los archivos `ET_EXEC` se mapean en sus direcciones fijas. Los archivos `ET_DYN` (PIE y el enlazador dinámico) se ubican en la arena de memoria.

## Intercepción de syscalls

Los programas de Linux x86-64 llaman al kernel con la instrucción `syscall` (bytes `0F 05`). Windows no la entendería. Antes de que el invitado se ejecute, `rewrite.rs` desensambla el código ejecutable con `iced-x86` y reemplaza cada `syscall`:

- El reemplazo por defecto es `int3` más un `nop`. El punto de interrupción lanza una excepción, y el VEH atiende la llamada y reanuda la ejecución después de ella.
- Ruta rápida: cuando una ventana de al menos 5 bytes termina en el `syscall`, se reemplaza por un `jmp rel32` hacia un pequeño stub que llama directamente al traductor (`sys::fast`). Una ventana se usa solo si ninguna instrucción dentro de ella bifurca ni usa direccionamiento relativo a RIP, y ningún destino de salto cae dentro de ella. En caso contrario, Elfo recurre a `int3`.

Como en Linux, una syscall, `fork` incluido, no altera ningún registro aparte de `rax`, `rcx` y `r11`. El código de Windows puede cambiar parte de los registros SIMD, y un proceso clonado empieza sin los demás, así que el stub guarda `xmm`, `ymm`, `zmm` y `mxcsr` en la pila durante la llamada (`simd.rs`).

Definir `ELFO_NO_TRAMP` (con cualquier valor) desactiva los stubs de salto, lo que resulta útil para comparar las dos rutas.

Solo se modifican los bytes que se demuestra que son instrucciones. Las secciones ejecutables también contienen constantes (tablas, textos) que se leen como código, así que la demostración parte de lo que el archivo declara como código (tabla de desenrollado, símbolos, puntos de entrada, tabla de funciones de Go) y sigue desde ahí los saltos, las llamadas y las tablas de `switch`. En un archivo sin tabla de desenrollado, como un programa estático después de `strip`, también cuenta una función a la que solo llevan punteros en los datos, siempre que toda la sección se lea como instrucciones; los bytes que el enlazador deja entre dos secciones no forman parte de ninguna. Un `syscall` seguido de la comparación y del salto hacia atrás que lo repiten tras una señal cuenta como tal aunque nada lleve hasta él. Una instrucción que tiene esos dos bytes dentro, en una constante, un desplazamiento o la distancia de un salto, pasa a un stub que hace lo mismo sin ellos (`rewrite/carry.rs`), ya que un salto a su interior los ejecutaría; cuesta alrededor de 1 ns cada vez, y nada en un salto condicional no tomado. Cualquier otro `0F 05`, dentro o fuera de las secciones declaradas como código, no se toca: su página se mapea sin permiso de ejecución y, cuando el programa llega a ella, el código se sigue desde la dirección exacta en la que está el procesador. Si eso demuestra que en la página no queda ningún `syscall` por encontrar, la página se abre; si no, lo que se ejecuta en ella se ejecuta desde una copia, que se libera cuando se desmapea la página. Esa página se abre ya en la primera llegada, con los registros de depuración de todos los hilos apuntando a los `0F 05` que siguen en duda, de modo que se ejecuta a plena velocidad y solo se detiene si uno de ellos está a punto de ejecutarse. Los registros son cuatro: cuando están ocupados, una página a la que el programa vuelve una y otra vez se los quita a la que los tiene desde hace más tiempo. Una instrucción que debe ejecutarse sola en su propia página lo hace con los demás hilos detenidos. Si otra cosa en la máquina toma esos registros, como hace un depurador, esas páginas se cierran de nuevo y así se quedan. Lo mismo ocurre cuando no hay nada libre para una copia al alcance de un salto. El código se reescribe una vez y luego se marca como lectura-ejecución (W^X). Una biblioteca de la imagen mapeada con permiso de ejecución es una vista copy-on-write de la propia imagen: solo se parchean las páginas con `syscall`, el resto lo comparten todos los procesos que la ejecutan y no ocupa memoria hasta que se ejecuta. Las páginas parcheadas tampoco se copian en cada proceso: en cuanto un segundo proceso mapea el mismo código, se ponen en una sección que todos los procesos del contenedor mapean. El resto del código ejecutable es una copia privada. Las regiones que el programa mapea como lectura-escritura-ejecución se tratan página por página.

Lo que el desensamblado encuentra en el código mapeado de una imagen del repositorio local se guarda junto a ella (`<imagen>.scans3`), así que los siguientes contenedores de la imagen no vuelven a desensamblar las mismas bibliotecas (unos 0,16 s de un arranque de PostgreSQL, 0,3 s de uno de MySQL). El contenedor solo indica en qué punto de la imagen tuvo que mirar: el loader fuera del sandbox lee esos bytes de la propia imagen y escribe el archivo, de modo que un contenedor no puede cambiar lo que otro hace con su código. El archivo se vuelve a crear cuando cambia la imagen, o la parte de Elfo que encuentra las instrucciones, y `rmi` lo elimina.

!!! note "Límite"
    Se suponen dos cosas: que una constante no contiene la distancia exacta a una función del archivo, y que una biblioteca sin tabla de desenrollado cuyo código se lee como instrucciones de principio a fin no tiene constantes. Una suposición equivocada cuesta una constante modificada, nunca un `syscall` que Elfo no ve: cada `0F 05` que puede ejecutarse está parcheado, sacado de su instrucción, en una página sin permiso de ejecución o vigilado por un registro de depuración. En el código que genera el programa (JIT) solo se modifica un `syscall` al que llega, porque el programa puede leer ese código; el resto se vigila del mismo modo. Las pruebas son `tests/jit.rs` y `constants_among_the_code_are_not_patched`, en `tests/musl.rs`.

### Almacenamiento local de hilo

Los programas de Linux acceden a los datos locales de hilo mediante el segmento `fs`. Con las instrucciones FSGSBASE (procesadores x86-64 desde 2012, habilitadas por Windows 10 en adelante), cada hilo del invitado carga su propia base en el registro FS y los accesos se ejecutan sin cambios. Windows pone el registro a cero al cambiar de hilo: el siguiente acceso falla, porque no hay nada mapeado cerca de la dirección 0, y el VEH restaura la base y repite la instrucción. Windows escribe ese fallo en la pila en uso, y una pila del invitado puede tener solo unos pocos KB (goroutines de Go); por eso los accesos que admiten un salto se reescriben de todos modos para leer la base desde el TEB del hilo, lo que no puede fallar.

La base se guarda en el campo ArbitraryUserPointer del TEB. Sin esas instrucciones, o con `ELFO_NO_FSGSBASE` definida, todo acceso debe usarlo: `fs:[disp]` y `fs:[reg+disp]` se reescriben del mismo modo. Cuando la instrucción es más corta que los 5 bytes del salto, las instrucciones simples siguientes van también al stub. Lo que queda (un salto en medio, instrucciones de pila) se deja como `int3` y el VEH lo emula (`fsemu.rs`, con operaciones ALU enteras en `alu.rs`).

## Modelo de memoria

`mm.rs` administra la memoria del invitado como un marcador de posición de NT (la arena) dividido en páginas de 4 KB, en dos capas:

- Regiones (VMA): lo que el invitado pidió con `mmap`, `mprotect`, `brk` y similares.
- Vistas: los mapeos reales de Windows, creados con `NtCreateSection`, `NtMapViewOfSection` y `NtUnmapViewOfSection` (`section.rs`), con los códigos de estado de NT convertidos a `errno`.

Los mapeos privados son de copia en escritura. Un archivo que crece se resuelve cuando el acceso provoca el fallo. Un archivo que se reduce se resuelve después de la syscall. NTFS no trunca un archivo mientras algún proceso tenga una vista de él, así que `neighbors.rs` hace que los demás procesos de Elfo suelten sus vistas, deja que el truncamiento ocurra y vuelve a colocar las vistas.

Los archivos que viven en RAM usan una estructura de bloques descrita en [Almacenamiento](storage.md#archivos-en-ram).

Un contenedor no copia la imagen a la RAM: un archivo de la imagen se lee de la imagen mapeada hasta que algo lo modifica. Los archivos grandes (64 KB o más) quedan alineados a página en el `<image>.flat` descomprimido, así que un `mmap` privado de un archivo sin cambios es una vista de ese archivo y sus páginas se leen bajo demanda.

### Fallos

Un acceso no válido (más allá del final de un mapeo de archivo, a un rango no mapeado o contra la protección de la página) se convierte en `SIGBUS` o `SIGSEGV`, entregado al manejador del invitado, y las instrucciones ilegales y los errores de división se convierten en `SIGILL` y `SIGFPE`. Sin manejador, el proceso muere, como en Linux.

## Procesos

- `fork`, `vfork` y `clone` usan `RtlCloneUserProcess`, la clonación nativa de procesos de NT, que ofrece semántica de copia en escritura. El hijo es un proceso nuevo de Windows. Los procesos de un mismo contenedor hacen `fork` a la vez.
- `execve` reemplaza el programa dentro del mismo proceso de Windows (`exec.rs`).
- Una imagen que el programa nuevo también carga se queda en memoria: el mismo programa, o el mismo
  cargador dinámico. Su código ya está reescrito, así que solo se renuevan sus datos desde el
  archivo, y 500 `fork` + `exec` de un applet de busybox tardan 0,95 s en vez de 1,29 s. Una imagen
  que el programa anterior desmapeó, cubrió con otra memoria o hizo escribible donde está el código
  se carga de nuevo (`loader.rs`).
- Las bibliotecas mapeadas otra vez no se decodifican otra vez: el código parcheado y sus stubs se
  guardan, en forma relativa, en la memoria que comparten los procesos del contenedor, y se escriben sobre
  el nuevo mapeo (`rewrite.rs`).
- El código de salida que ve el padre es el valor de `exit` del invitado enmascarado con `0xff`. La muerte por señal se informa como 128 más el número de la señal.
- Una tabla en una sección compartida (`tree.rs`) registra el padre, el grupo de procesos, la sesión, el estado de detención y las señales pendientes de todo el árbol de procesos.
- Las señales en cola obedecen a `RLIMIT_SIGPENDING`, cuyo valor predeterminado es la mitad de `kernel.threads-max`, que a su vez sale de la memoria de la máquina como lo calcula Linux: pasado el límite, `sigqueue` y `tgkill` de una señal de tiempo real fallan con `EAGAIN` y `kill` entrega sin lo que lleva la señal. Los temporizadores POSIX no cuentan para él.
- `sched_setaffinity`, `sched_setscheduler`, `sched_setattr`, `setpriority` y sus formas `get` llegan a cualquier proceso del contenedor, `setpriority` también por grupo de procesos y por usuario, con los resultados y errores de Linux (`ESRCH`, `EPERM` según las credenciales, `EACCES` por encima de `RLIMIT_NICE`). `sched_rr_get_interval` da 100 ms con `SCHED_RR`, 0 con `SCHED_FIFO` y la porción del planificador justo en los demás.
- `SCHED_DEADLINE` se acepta y se informa como en Linux, con sus rechazos: `EINVAL` para un runtime, deadline y período que no encajan, `EPERM` sin `CAP_SYS_NICE` (o para un hilo que no puede ejecutarse en todos los procesadores), `EBUSY` por encima del 95 % de los procesadores o para una afinidad que deje alguno fuera, y `EAGAIN` para `fork` e hilos nuevos sin `SCHED_FLAG_RESET_ON_FORK`. Windows no tiene planificador por plazos: ese hilo se ejecuta con la prioridad de hilo crítica en el tiempo (15), como los de `SCHED_FIFO` y `SCHED_RR`. No se reserva ni se impone tiempo de ejecución, `SCHED_FLAG_DL_OVERRUN` no envía `SIGXCPU`, y el 95 % se cuenta en cada contenedor por separado.
- El estado compartido que debe sobrevivir a `fork` (archivos en RAM, IPC SysV, bloqueos) vive en memoria que se hereda en la misma dirección.
- El hijo avisa al padre de que terminó en cuanto ya no retiene nada que el padre pueda notar (descriptores, bloqueos, vistas de archivos en disco), sin esperar a que Windows desmonte el proceso. Un hijo con otros hilos aún en ejecución es informado por Windows.
- Los archivos en RAM los retiene para el contenedor un proceso creado solo para eso, que no tiene hilos y nunca se ejecuta. Los demás toman un handle únicamente de los archivos que tienen abiertos, así que `fork` y el fin de un proceso cuestan según lo que esté abierto, y no según cuántos archivos tenga el contenedor (vea [Almacenamiento](storage.md#archivos-en-ram)).
- Cuando termina el primer proceso de un contenedor, los demás se matan, como hace Linux con un espacio de nombres de PID. Los contenedores que comparten el espacio de PID no se ven afectados.

## Hilos

Cada hilo del invitado es un hilo de Windows. Su base fs vive en su TEB. Una compuerta hace que `fork` espere hasta que los demás hilos salgan del cargador, de modo que un clon nunca capture un hilo en medio del código del cargador.

Las colas de espera de futex viven en la memoria del cargador (`futex.rs`). Tras un `fork`, cada proceso tiene su propia cola: quien despierta un futex compartido entre procesos también hace sonar un evento con nombre, así que quien espera en otro proceso despierta enseguida, y además vuelve a mirar la palabra de vez en cuando, algo que Linux permite como despertar espurio. Los bloqueos `fcntl` y `flock` despiertan a quienes esperan del mismo modo.

## Señales

`signals.rs` y sus submódulos implementan las disposiciones, las máscaras, la entrega en la pila del invitado, `rt_sigreturn` y los temporizadores (`alarm`, `setitimer`, `timer_create`). La entrega construye un marco de señal en la pila del invitado y desvía el hilo hacia el manejador. Las señales enviadas a otros procesos usan la tabla del árbol de procesos.

## Archivos, tuberías y sockets

Las operaciones 1:1 van directamente a Windows. Las tuberías usan tuberías de NT. Los sockets usan Winsock; los sockets de datagramas `AF_UNIX` se transportan sobre UDP loopback, y `SOCK_SEQPACKET` es un flujo con prefijo de longitud. El tráfico de un stream `AF_UNIX` no toma ningún bloqueo compartido hasta que se envía un descriptor por él (`SCM_RIGHTS`). `poll`, `select` y `epoll` esperan los sockets mediante el AFD poll de NTDLL (`afd.rs`) y despiertan en cuanto hay tráfico; Windows no ofrece nada en qué esperar datos de una tubería, así que quien escribe, lee o cierra una tubería, FIFO, `eventfd` o cola de mensajes del contenedor hace sonar un evento con nombre en el que duermen los que esperan (`bell.rs`); sin nadie esperando, hacerlo sonar cuesta una lectura de memoria. Lo que se escribe desde fuera del contenedor, la consola y los archivos se comprueban periódicamente. El AIO nativo de Linux ejecuta cada solicitud en el momento de enviarla. Un archivo abierto con `O_SYNC` u `O_DSYNC` se escribe directamente en el disco (write-through). Los enlaces simbólicos son enlaces relativos nativos cuando es posible; en caso contrario, un punto de reanálisis al estilo WSL. Los permisos Unix se conservan en una tabla virtual indexada por el ID de archivo NTFS, y `cred.rs` aplica las comprobaciones de usuario y grupo. Un nombre nuevo cuenta desde el principio con su dueño y modo: una comprobación que lo rechazaría mientras otro proceso aún lo crea se repite.

Otros objetos simulados: FIFO, bloqueos `fcntl` y `flock` (en una sección con nombre compartida), `inotify`, `SCM_RIGHTS`, `eventfd`, `timerfd`, `pidfd`, memoria compartida, semáforos y colas SysV, una vista `netlink` de los adaptadores de red y pseudoterminales (`/dev/ptmx`, `/dev/pts/N`), con la disciplina de línea en el cargador. El terminal de `-t` es uno de ellos, con su estado en la memoria compartida del contenedor; el otro lado es la consola, o archivos en `exec -t`.

La posición es del archivo abierto, como en Linux: los descriptores compartidos por `dup`, `fork` o `SCM_RIGHTS` siguen desde donde quedó el otro, también en una carpeta y en un archivo de `/proc`. Un usuario que no sea root, y root sin `CAP_DAC_OVERRIDE`, necesita permiso de búsqueda en cada carpeta del camino hasta un nombre (`EACCES`), en toda llamada que nombra un archivo. Cada lectura de un socket `SOCK_SEQPACKET` recibe un mensaje entero, también con varios lectores.

## /proc

`procfs.rs` sirve un `/proc` virtual:

- `/proc/self` y `/proc/<pid>`: `auxv`, `cgroup`, `cmdline`, `comm`, `cwd`, `environ`, `exe`, `fd/`, `fdinfo/`, `io`, `limits`, `maps`, `mem`, `mountinfo`, `mounts`, `ns/`, `oom_score`, `personality`, `root`, `smaps`, `smaps_rollup`, `stat`, `statm`, `status`, `task/`
- `/proc/meminfo`, `/proc/cpuinfo`, `/proc/uptime`, `/proc/version`
- El nombre de un proceso y de cada hilo (`prctl(PR_SET_NAME)`, `pthread_setname_np`) está en `comm`, `Name` y `stat`, también para los demás procesos. Los hilos de un proceso escriben el `task/<tid>/comm` unos de otros; `execve` pone el nombre del nuevo programa
- `personality(2)` se guarda para cada hilo y pasa a sus hijos y a los nuevos programas; está en `/proc/<pid>/personality`. Con `ADDR_NO_RANDOMIZE` (como la pone un depurador) el siguiente `execve` coloca el programa, su heap, sus mapeos y su pila en las mismas direcciones en cada ejecución; sin ella las elige Windows. `PER_LINUX32` y `UNAME26` cambian lo que dice `uname`, `STICKY_TIMEOUTS` y `READ_IMPLIES_EXEC` actúan como en Linux, y las demás opciones solo se guardan
- En `task/<tid>`, `Pid` y el campo 1 de `stat` son el hilo y `Tgid` es su proceso. `/proc/<tid>` de un hilo que no es el primero se abre, aunque `/proc` no lo liste
- Un proceso iniciado por `exec` tiene su padre fuera del contenedor: `PPid` y `getppid()` son 0, como con Docker
- `status` tiene `FDSize` (el espacio de la tabla de descriptores), `SigQ` (señales en cola del usuario / `RLIMIT_SIGPENDING`), `VmPin` (0: nada fija memoria), `VmLck` (lo que retienen `mlock`, `mlock2`, `MAP_LOCKED` y `mlockall`, dentro de `RLIMIT_MEMLOCK` y con los errores de Linux; nada se mantiene en RAM por ellos) y `VmPTE` (las tablas de páginas que Linux usaría para las páginas mapeadas). `Cpus_allowed` tiene un dígito por cada cuatro procesadores de la máquina, con una coma cada 32 procesadores. `/proc/thread-self` lleva a la carpeta del hilo que llama
- `/proc/<pid>/root/...` y `/proc/<pid>/cwd/...` llevan a los archivos dentro de esas carpetas, también en medio de una ruta y para los demás procesos del contenedor
- `mounts`, `limits`, `oom_score` y `oom_score_adj` de un proceso, `/proc/sys` y también `/sys/class/net` y `/sys/fs/cgroup`
- `maps`, `smaps`, `fd`, `fdinfo`, `io`, `stat`, `statm`, `status`, `auxv` y `ns` se le preguntan al propio proceso, también cuando una señal lo detuvo o el contenedor está en pausa. `smaps` y `smaps_rollup` se miden página a página, y `VmRSS` es su suma, sin la memoria del cargador. Una página que Windows quitó del working set es residente pero no `Referenced`, y está en `Swap` cuando solo queda en el archivo de paginación

Algunos campos de `stat` se informan como cero.

## Entorno del invitado

El invitado no ve el entorno de Windows.

Un proceso de un contenedor recibe lo que da Docker: `PATH` (el valor por defecto de abajo) y `HOSTNAME`, sobre ellos las variables de la imagen y del usuario (`-e`, `--env-file`, `environment`), `TERM=xterm` solo con terminal (`-t`) y `HOME`, cuando no está definido, de la entrada en `/etc/passwd` del usuario con el que corre el proceso (`/` si no la hay). `exec` usa las variables del contenedor, con el `HOME` de su propio usuario y el `TERM` de su propio terminal; un healthcheck no tiene terminal. Un `RUN` de un build no tiene `HOSTNAME`.

Para un programa ejecutado directamente (`elfo ./prog`), el cargador elimina todas las variables `ELFO_*`, `LOADER_TRACE`, `PROCESSOR_*`, una lista de variables exclusivas de Windows y cualquier valor que sea una ruta de Windows. Luego completa valores por defecto cuando faltan:

| Variable | Valor por defecto |
| --- | --- |
| `PATH` | `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin` |
| `HOME` | `/root` |
| `USER` | `root` |
| `LOGNAME` | `root` |
| `SHELL` | `/bin/sh` |
| `TERM` | `xterm-256color` |

## Rastreo

Define `LOADER_TRACE` para que las partes internas del cargador impriman líneas `[trace]` en stderr. Al terminar, cada proceso indica cuántas veces llegó a una página mapeada sin permiso de ejecución: muchas llegadas a la misma página hacen lento un programa. `LOADER_TRACE=calls` no imprime el rastreo: al terminar, cada proceso indica, en líneas `[calls]`, cuántas veces hizo cada llamada al sistema y cuánto tardaron, y las peticiones que hizo al cargador fuera del sandbox.
