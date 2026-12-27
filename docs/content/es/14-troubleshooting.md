---
title: Solución de problemas
section: Referencia
---

# Solución de problemas

## Las rutas que empiezan con / se reescriben (Git Bash)

Git Bash convierte argumentos como `/nonexistent` en `C:/Program Files/Git/nonexistent`. Desactiva la conversión:

```bash
export MSYS_NO_PATHCONV=1
elfo fixtures/alpine/busybox ls /nonexistent
```

PowerShell no hace esto.

## Un contenedor no puede leer ni escribir una carpeta del host

El invitado solo puede alcanzar archivos del host a través de los volúmenes y bind mounts declarados (véase [Aislamiento](isolation.md)). Una ruta fuera de ellos falla con un error de acceso. Compruebe que:

- La carpeta figure en `volumes` (o en `--volume`, `--mount`).
- La ruta sea absoluta y no use `..`.
- Un enlace simbólico dentro del volumen no apunte hacia fuera de él.

El AppContainer también necesita ejecutar el ejecutable del cargador desde un lugar que pueda leer. Elfo copia `elfo.exe` en la carpeta del perfil del AppContainer para ello. Si ves un error de acceso al iniciar un contenedor, prueba con `ELFO_SANDBOX=1` (solo Job Object) para averiguar si el AppContainer es la causa.

## Depuración con el aislamiento desactivado

```powershell
$env:ELFO_SANDBOX = "0"
elfo run app.tar
```

`ELFO_SANDBOX=0` quita el AppContainer y el Job Object. Úsalo para separar un problema de aislamiento de un problema de traducción y luego vuelve a activarlo.

## Rastreo

```powershell
$env:LOADER_TRACE = "1"
elfo fixtures\alpine\busybox echo hi 2> trace.log
```

El cargador imprime líneas `[trace]` en stderr. Para comparar las dos rutas de intercepción, define `ELFO_NO_TRAMP=1`.

## Una syscall no está implementada

Elfo implementa una parte de la superficie de llamadas al sistema de Linux. Si un programa falla por una syscall o función que falta, consulta [Compatibilidad](compatibility.md). Como en Linux, no se imprime nada: el programa recibe un errno, normalmente `ENOSYS`. Define `LOADER_TRACE` para ver la llamada.

## Un programa termina enseguida, o no recibe entrada

Sin `-i` el programa de `run` no recibe entrada, como en Docker: un shell o un programa que lee una tubería (`... | elfo run`) necesita `-i`, y un shell en una terminal, `-it`.

## "another version of Elfo started it, restart it with this one"

El contenedor lo inició otra versión de Elfo. Deténgalo e inícielo con esta. Véase [Contenedores de otra versión](containers.md#contenedores-de-otra-versión).

## Procesos huérfanos y registros obsoletos

- Los procesos de un contenedor terminan con el primero, también con `ELFO_SANDBOX=0`. En los otros modos el Job Object también los termina con el lanzador. El cliente o la ventana que inició el contenedor puede desaparecer: el contenedor sigue.
- Los registros en `ELFO_HOME\run\<pid>` de procesos que ya no existen se limpian la siguiente vez que Elfo lista los contenedores, y esos contenedores se registran con el código de salida 137.
- Si necesitas limpiar a mano, detén el contenedor con `elfo kill <name>` o `elfo rm -f <name>`.

## `fork` u `open` falla con "Cannot allocate memory"

Los procesos de un contenedor comparten un área de memoria de tamaño fijo para lo que todos ven (nombres de los archivos en RAM, archivos abiertos, sockets, procesos). Cuando se llena, `fork`, `open`, `mkdir`, `link`, `rename` y similares devuelven `ENOMEM` y el contenedor sigue en marcha; termine procesos o borre archivos para liberar espacio. Un proceso que muere dentro del cargador imprime su mensaje y termina como por `SIGABRT` (código de salida 134), sin detener a los demás.

## Un directorio de un volumen no se puede renombrar, o un nombre falta por un momento

NTFS se niega a renombrar un directorio mientras algo en él está abierto (`STATUS_ACCESS_DENIED`, 0xC0000022). Elfo aparta lo que los procesos del contenedor tienen abierto, renombra el directorio y lo devuelve a su sitio, de modo que en NTFS `rename` funciona como en Linux. Lo que queda:

- Un archivo que un programa de Windows abrió sin `FILE_SHARE_DELETE` (muchos editores y Office lo hacen) no se puede mover: tras unos 50 ms el invitado recibe `EBUSY`. Cierre el programa, o el archivo en él.
- Otros sistemas de archivos (FAT, exFAT, algunos recursos de red) no tienen esos pasos: un directorio con un archivo abierto da `EACCES`, y los archivos de `O_TMPFILE` no pueden recibir un nombre.
- `RENAME_EXCHANGE` de dos archivos nunca deja un nombre sin archivo. Con un directorio, y al renombrar un directorio en uso, son varios pasos: los procesos de los contenedores esperan al último, pero un programa de Windows puede ver que falta un nombre. Si el proceso que lo hace termina entre dos pasos, la nota que dejó junto a los nombres se usa para completar o deshacer la operación en la siguiente mirada: un nombre que se echa en falta, o el listado de su carpeta (dos archivos, que conservan sus nombres todo el tiempo, se resuelven en ese listado). Un corte de energía puede perder esa nota, y entonces algo queda con un nombre que empieza por `.elfo~` en lo alto del volumen, que el invitado no ve: renómbrelo de vuelta desde Windows.
- Un archivo que un programa de Windows mantiene abierto sin dejar que otros lo borren (sin `FILE_SHARE_DELETE`) conserva su nombre: NTFS rechaza `unlink`, renombrarlo, renombrar otro archivo encima y renombrar una carpeta por encima de él, con todas las llamadas que tiene, y el invitado recibe `EBUSY`. Linux quitaría el nombre al instante. Un programa que comparte el borrado, como se abren los archivos de los contenedores, no cambia nada de lo que hace Linux.
- Un segundo nombre para un enlace a un directorio (`ln` de un enlace simbólico, `linkat`): cuando Elfo puede crear enlaces nativos de Windows (Modo de desarrollador o administrador), NTFS rechaza un segundo nombre para ellos. Antes, el enlace se cambia por uno que solo Elfo sigue, con el mismo destino, dueño y fechas. No es un único paso atómico, y desde entonces los programas de Windows no siguen ese enlace.

## Antivirus

Elfo reescribe código máquina en memoria y ejecuta un manejador de excepciones vectorizado, lo que algunos productos de seguridad pueden marcar. Si un producto bloquea o ralentiza el cargador, agrega una exclusión para la carpeta que contiene `elfo.exe`. Es una precaución general; el repositorio no documenta ningún producto específico.

## El primer acceso a los archivos de un volumen es lento

Un programa que recorre muchos archivos de un volumen o de un bind mount tarda milisegundos por archivo la primera vez y una fracción de eso la segunda. Normalmente es un analizador de archivos en tiempo real en el host, que examina cada archivo cuando se abre por primera vez después de escribirse. Los archivos de la imagen no pasan por él uno a uno, porque el contenedor los tiene en memoria.

Para saberlo, lee la misma carpeta dos veces con un programa nativo de Windows: si su primera pasada también es lenta y la segunda rápida, el tiempo es del analizador y no de Elfo. `LOADER_TRACE=calls` muestra lo mismo dentro del contenedor: el tiempo está en las aperturas (llamada 257), y solo en la primera ejecución.

Dejar una carpeta fuera del análisis, o tener los volúmenes en un Dev Drive, es una decisión del administrador de la máquina.

## Muchos procesos a la vez en los archivos de un volumen

Windows abre los archivos de una misma carpeta uno tras otro. En la máquina usada para estas mediciones, programas comunes de Windows abren de 22.000 a 24.000 archivos por segundo de la misma carpeta, sean 8 o 16 procesos, y con una carpeta para cada proceso 73.000 con 8 y 126.000 con 16. Cambiar archivos (crear, escribir, cerrar) está limitado en todo el volumen: con una carpeta cada uno, 8 procesos comunes de Windows hacen juntos 2,9 veces lo que hace uno.

Un contenedor tiene los mismos límites en un volumen con nombre o en un bind mount. Reparte en varias carpetas los archivos que los procesos leen a la vez, por ejemplo una por worker, y deja en memoria los archivos que se crean y se descartan: la raíz del contenedor y un `tmpfs` no tienen ese límite.

## Errores de memoria en el invitado

Un invitado que accede a memoria más allá del final de un archivo mapeado o fuera de cualquier mapeo recibe `SIGBUS` o `SIGSEGV`, como en Linux; sin manejador, muere con código de salida 135 o 139. Ejecuta con `LOADER_TRACE` para encontrar el acceso. En un contenedor con límite de memoria, un proceso que muere con 137 fue terminado por el OOM killer.

Un programa al que se le responde que no hay memoria (`ENOMEM`, o `EAGAIN` para un hilo nuevo) sin tener un límite propio está en el límite de un Job de Windows que rodea a Elfo o en el del archivo de paginación de la máquina.

## Un contenedor con límite de memoria muere con 137 al escribir archivos

Los archivos que un contenedor escribe en su propia raíz no cuentan para `--memory`, como no cuenta la caché de páginas en Linux: ocupan RAM y archivo de paginación de Windows, así que un contenedor puede escribir archivos mayores que su límite mientras Windows tenga espacio. Lo que sí cuenta, como en Linux, es el contenido de un `tmpfs`, de `/dev/shm` o de un memfd, además de la memoria anónima compartida: un proceso que escribe ahí más de lo que cabe en el límite es terminado con código de salida 137. Un programa que escribe archivos temporales grandes en uno de esos lugares necesita un límite mayor, o sus archivos en la raíz del contenedor o en un volumen.

## Un contenedor no puede alcanzar otro servicio

- Los servicios deben compartir una red, y ninguno puede usar `network_mode: none`.
- Usa el nombre del servicio o un alias, no una IP: sin `ipv4_address`, el contenedor toma una dirección libre de la subred, que puede cambiar.
- Un servicio que no está escuchando produce "connection refused".
