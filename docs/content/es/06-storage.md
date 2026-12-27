---
title: Almacenamiento
section: Conceptos
---

# Almacenamiento

Elfo tiene dos mundos de datos: el sistema de archivos propio del invitado (en RAM para un contenedor) y el disco del host (volúmenes y bind mounts). Esta página explica cómo funciona cada uno y cómo se conectan.

## Principios

- La memoria del invitado es memoria de la aplicación. Un archivo en RAM y un `mmap` sobre él viven en la memoria del cargador y desaparecen cuando el proceso termina. Nada de eso va a un archivo del host, excepto la capa escribible de un contenedor, que se guarda para que `stop` y `start` la conserven.
- Una escritura en un archivo del invitado que vive en disco escribe en el disco real, con el comportamiento de un archivo real.
- Las operaciones que se corresponden 1:1 con Windows van directamente a Windows. Solo se simula lo que Windows no tiene.

## Modo independiente

Con `loader <program>`, la raíz del invitado es la carpeta del programa, o la carpeta indicada en `ELFO_ROOT`. Todo está en disco, a menos que indiques lo contrario con `ELFO_TMPFS`, una lista separada por comas de prefijos de rutas del invitado que se mantienen en RAM:

```powershell
$env:ELFO_TMPFS = "/tmp,/run"
elfo fixtures\alpine-dyn\busybox sh -c "echo x > /tmp/a"
```

Un valor de `/` pone todo en RAM. Si `ELFO_TMPFS` no está definida, todo está en disco.

## Modo contenedor

En `elfo run <image>`, el sistema de archivos de la imagen se carga en la memoria del cargador. Un contenedor con registro (`run` con opciones, `create`, Compose) guarda lo que cambia como capa escribible (`layer.tar` y `layer.changes`), así que `stop` y `start` lo conservan; `rm` y `--rm` la descartan. La forma corta `elfo run <image>` no conserva nada. Hasta entonces, los cambios ocupan espacio del archivo de paginación de Windows, no la memoria de `-m`: un contenedor puede escribir archivos más grandes que su límite, siempre que Windows tenga sitio para ellos (RAM más archivo de paginación). Para compartir datos o conservarlos tras `rm`, monta un volumen o un bind mount.

### Volúmenes

| Tipo | Sintaxis | Ubicación en el host |
| --- | --- | --- |
| Volumen con nombre | `name:/path` | `ELFO_HOME\volumes\<name>` |
| Bind mount | `D:\data:/path`, o la forma larga `type: bind` | La carpeta del host indicada |
| Volumen anónimo | `VOLUME` de la imagen, o `-v /path` | `ELFO_HOME\volumes\<nombre de 64 hex>` |
| tmpfs | `tmpfs: /path`, `--tmpfs /path` | Solo RAM |

Reglas:

- El nombre de un volumen con nombre no debe estar vacío, no debe contener `/`, `\` ni `:`, y no debe empezar con un punto. En la sintaxis corta, un origen sin barra ni letra de unidad es un volumen con nombre; una letra de unidad como `D:\data` indica una ruta.
- Un volumen anónimo es un volumen normal con un nombre de 64 dígitos hexadecimales, listado por `volume ls`. Requiere un contenedor con nombre. `rm` lo conserva; `rm -v` o `--rm` lo eliminan.
- Un `VOLUME` de la imagen se convierte en un volumen anónimo a menos que ya haya algo montado en ese lugar.
- Los montajes tmpfs son directorios en RAM, con modo 1777 por defecto. Las opciones `size`, `mode`, `uid` y `gid` se aplican; las demás opciones de montaje no cambian nada. Su contenido no forma parte de la capa escribible.
- Los montajes de solo lectura se respetan.
- Los montajes se ven como en Docker en `/proc/mounts`, `/proc/self/mountinfo`, `df`, `statfs` y `st_dev`: la raíz overlay, `/proc`, `/dev`, `/sys`, el cgroup, `/dev/shm` con su tamaño, los volúmenes y bind mounts, `/etc/hosts`, `/etc/hostname`, `/etc/resolv.conf` y cada tmpfs (la mitad de la memoria cuando no tiene `size`).

### Copy-up

Cuando un volumen con nombre o anónimo (bajo `ELFO_HOME\volumes`) está vacío, no es de solo lectura y no tiene caché, Elfo lo llena con el contenido de la imagen para ese punto de montaje, como hace Docker. Los bind mounts y los volúmenes de solo lectura nunca se tocan.

Los contenedores que se ejecutan a la vez y montan el mismo volumen o carpeta se encuentran allí como en Linux: FIFOs, sockets Unix (incluidos `SO_PEERCRED` y los descriptores pasados con `SCM_RIGHTS`, entre ellos un epoll con lo que observa), observaciones `inotify` y el modo y el propietario fijados con `chmod` y `chown`. Un nombre de socket abstracto pertenece al espacio de nombres de red, así que solo lo alcanzan los contenedores que comparten uno. Los descriptores `memfd`, `eventfd`, `timerfd`, `inotify` y de colas de mensajes POSIX también pasan: quien recibe comparte el mismo contenido, mapeo, contador, observaciones o cola, incluso después de que el remitente termine. Un archivo del sistema de archivos en memoria del propio contenedor (un `tmpfs` o `/dev/shm` que no comparte) también pasa: a partir de ahí los dos contenedores tienen el mismo archivo, con sus mapeos y su posición, y el nombre sigue en el del remitente. Un archivo de un volumen NFS y un dispositivo de sonido también pasan, incluso a un contenedor que no tiene ninguno de los dos. Como en Linux, un epoll que tienen varios procesos, después de `fork` o por `SCM_RIGHTS`, es un solo conjunto: lo que uno registra, cambia, quita o consume como one-shot vale para todos.

Lo que un programa de Windows cambia en un bind mount (un editor que guarda un archivo, `git checkout`, una compilación) genera eventos `inotify` en los contenedores que lo observan, así que los observadores de archivos y la recarga en caliente funcionan: `IN_CREATE`, `IN_MODIFY`, `IN_CLOSE_WRITE`, `IN_ATTRIB`, `IN_DELETE`, `IN_MOVED_FROM` e `IN_MOVED_TO`. Windows no indica cuándo se abre o se cierra un archivo, así que en estos cambios `IN_OPEN` llega con la primera escritura e `IN_CLOSE_WRITE` cuando el archivo lleva 100 ms sin cambios; un cambio solo de fechas que las deja iguales se informa como escritura. Cuando un programa de Windows pone otra carpeta en el lugar de una que un contenedor estaba usando, los modos de la nueva valen al cabo de una décima de segundo como máximo.

### Opciones del controlador de volumen

`docker volume create --opt` y el `driver_opts` de Compose aceptan lo que acepta el controlador `local` de Docker:

| Opciones | Montaje |
| --- | --- |
| `type=tmpfs`, `o=size=,mode=,uid=,gid=` | Memoria, compartida por los contenedores que montan el volumen a la vez (el primero lo llena con lo que su imagen tiene ahí); desaparece cuando se detiene el último |
| `type=none`, `o=bind`, `device=<carpeta>` | La carpeta del host |
| `type=cifs`, `device=//servidor/recurso[/dir]`, `o=username=,password=,domain=,addr=,vers=,port=` | El recurso compartido de Windows, mediante el cliente SMB de Windows; sin `username`, las credenciales de su sesión. Un `port` distinto de 445 exige Windows 11 24H2 o Server 2025. Windows negocia el dialecto más nuevo que tengan ambos lados: un `vers` más nuevo que el del servidor hace fallar el montaje |
| `type=nfs` o `nfs4`, `device=:/export`, `o=addr=,vers=,port=,mountport=,ro,soft,nolock` | El export del servidor, mediante el cliente NFS propio de Elfo (sin característica de Windows ni administrador) |

Una opción que el controlador no conoce se rechaza al crear el volumen.

#### NFS

Elfo habla NFSv3 (con el protocolo de montaje y, para los bloqueos, NLM) y NFSv4.0, 4.1 y 4.2, sobre TCP (NFSv3 también sobre UDP, `proto=udp`) y sobre IPv4 o IPv6 (`addr=fd00::1`, `proto=tcp6`), con `AUTH_SYS`; sin `vers` prueba la versión 4 y después la 3. El montaje es `hard` salvo que se indique `soft`. El invitado ve los archivos del servidor como están en cada búsqueda, listado y lectura, así que lo que cambian otros clientes se ve al momento; un export vacío recibe los archivos que la imagen tiene en el punto de montaje (salvo con `nocopy`); un archivo borrado mientras está abierto se conserva con un nombre `.nfs…` hasta el último cierre; los bloqueos `fcntl` y `flock` también se piden al servidor. Lo que un programa escribe por un mapeo compartido llega al servidor en `msync`, `munmap`, `close` y al salir, y cada 5 segundos. Cuando el servidor se reinicia, los bloqueos mantenidos se recuperan durante su periodo de gracia (`CLAIM_PREVIOUS` y bloqueos con reclaim en la versión 4, reclaim de NLM en la versión 3, detectado por el cambio del verificador de escritura). En la versión 4, cuando el servidor indica los propietarios por nombre en lugar de número (`root@dominio`), `root` se muestra como 0; los demás nombres, para los que el cliente no tiene tabla, se muestran como 65534. Como en Linux, la versión 4 sobre UDP se rechaza.

##### Kerberos

Con `o=sec=krb5`, `krb5i` (mensajes firmados) o `krb5p` (mensajes cifrados), las peticiones usan `RPCSEC_GSS`; de una lista como `sec=krb5p:krb5i` se toma el primero. Elfo tiene su propio cliente Kerberos, así que el equipo no necesita estar en un dominio, y lee de `ELFO_HOME` (por defecto `%USERPROFILE%\.elfo`) los archivos que un host Linux con Docker guarda en `/etc` y `/tmp`:

| Archivo | Qué es |
|---|---|
| `krb5.conf` | `default_realm`, el `kdc` de cada realm (sin él, los registros `_kerberos._tcp` del realm en DNS), `[domain_realm]`, `permitted_enctypes` y `dns_lookup_kdc` |
| `krb5.keytab` | Las claves de la máquina, que usan las peticiones de `root`: el principal `NOMBRE$`, `root/…`, `nfs/…` o `host/…`, elegido como lo hace `rpc.gssd` |
| `krb5cc_<uid>` | Una caché de credenciales (`kinit -c`) para las peticiones del usuario `<uid>`; a un usuario sin ella se le deniega el acceso |

El principal del servidor es `nfs/<nombre>`, donde el nombre es el de `device` cuando es un nombre de dominio (`device=nfs.example.com:/export`), y si no el que DNS tiene para la dirección. Los enctypes son `aes256-cts-hmac-sha1-96`, `aes128-cts-hmac-sha1-96`, `aes256-cts-hmac-sha384-192`, `aes128-cts-hmac-sha256-128`, `camellia256-cts-cmac` y `camellia128-cts-cmac`. Cuando un KDC remite al cliente a otro realm (referral), se sigue el camino, incluidos los realms intermedios de una relación de confianza entre realms.

La máquina también puede demostrar quién es con un certificado (PKINIT), como hace la biblioteca Kerberos de `rpc.gssd`: `pkinit_identities` (`FILE:certificado,clave` o `DIR:carpeta`, en PEM, o `PKCS12:archivo`, con clave RSA o ECDSA; un archivo PKCS#12 se abre con contraseña vacía, pues no hay a quién preguntar) y `pkinit_anchors`, en `[libdefaults]` o en el realm, con `pkinit_kdc_hostname` y `pkinit_dh_min_bits` cuando haga falta; las rutas relativas están en `ELFO_HOME`. Se usa cuando el KDC lo ofrece; el principal sigue saliendo de `krb5.keytab`.

## MAP_SHARED y escritura diferida

Un mapeo `MAP_SHARED` con permiso de escritura de un archivo en disco se vuelca al archivo en `munmap`, `msync` y al salir del proceso. Los mapeos privados nunca se vuelcan.

## Archivos en RAM

Los archivos en `ELFO_TMPFS` y el sistema de archivos propio del contenedor son archivos en RAM. Un archivo en RAM es una lista de segmentos. Cada segmento es una sección paginada de `step` bytes, reservada de antemano con `SEC_RESERVE` y confirmada a medida que el archivo crece. Los segmentos nunca se mueven, así que un mapeo compartido coloca una vista por segmento.

Un archivo que viene de la imagen no se copia a estos segmentos: se lee de la imagen mapeada hasta que algo lo modifica.

`ELFO_GROWS` define el tamaño del segmento:

| Valor | Significado |
| --- | --- |
| `kb:N`, `mb:N`, `gb:N` | Tamaño del segmento, redondeado hacia arriba a un múltiplo de 64 KB |
| sin definir | `mb:2` |

Un valor no válido imprime `[loader] ELFO_GROWS invalid (<value>); using mb:2`.

Cómo se devuelve la memoria:

- Eliminar un archivo y cerrar su último descriptor o mapeo cierra sus secciones.
- Un `ftruncate` que reduce el archivo libera segmentos completos.
- `fallocate` con `PUNCH_HOLE` libera segmentos completos.
- `madvise(DONTNEED)` devuelve páginas; `MADV_FREE` y `MADV_REMOVE` se corresponden con `MEM_RESET` y una perforación de hueco.

En una medición registrada en las notas del proyecto, el conjunto de trabajo bajó de 262 MB a 6 MB tras operaciones de archivo sobre 256 MB. El kernel cobra aproximadamente `step/256` por archivo (8 KB con `mb:2`). Un archivo puede tener hasta 4 millones de segmentos (8 TB con `mb:2`). El valor por defecto `mb:2` fue el paso más pequeño dentro del 10 % del mejor resultado en esas mediciones; mapear repetidamente archivos muy grandes se beneficia de un paso mayor.

El estado de los archivos en RAM vive en memoria compartida por el árbol de procesos y `fork` lo hereda en la misma dirección, así que los procesos de un mismo contenedor ven los mismos archivos en RAM. Las secciones que guardan el contenido pertenecen a un proceso por contenedor, que no tiene hilos y nunca se ejecuta; los demás las obtienen al abrir un archivo.

!!! note "Actualización con contenedores en ejecución"
    Los contenedores iniciados por versiones de Elfo que guardan estructuras distintas en la memoria no comparten IPC ni volúmenes `tmpfs`, y sus sockets Unix no se encuentran: para uno, nadie escucha en la ruta ni en el nombre abstracto del otro (`ECONNREFUSED`), así que tampoco pasan descriptores con `SCM_RIGHTS`. Los bloqueos de archivos en el disco, los puertos publicados y las direcciones de las redes los comparten todas las versiones desde la 0.2.3. Un volumen `tmpfs` que monta un contenedor en ejecución de otra versión se rechaza con un mensaje, en lugar de aparecer vacío. Reinicie los contenedores antiguos después de actualizar; vea [Contenedores](08-containers.md#contenedores-de-otra-versión).

## La extensión de caché

La clave `cache` es una extensión de Elfo para los bind mounts. Agrega una caché de escritura diferida delante de una carpeta del host, de modo que muchas escrituras pequeñas lleguen al disco en lotes. Solo se acepta en la sintaxis larga de volúmenes:

```yaml
services:
  app:
    image: app.tar
    volumes:
      - type: bind
        source: D:\data
        target: /data
        cache: 8MB
```

| Forma | Significado |
| --- | --- |
| `cache: direct` | Sin caché |
| `cache: 8MB` (o `1gb`, etc.) | Caché de ese tamaño, con el log en disco |
| `cache: {size: 8MB, storage: file, path: ...}` | Forma de mapa. `size` es obligatorio. `storage` es `file` o `ram`. `path` reemplaza la ubicación del log. Las claves desconocidas son un error. |

Cómo se comporta:

- El log de escritura diferida es `<volume>\.elfo\cache.bin` por defecto (magic `ELFOCAC1`) y se oculta de los listados de directorio.
- Una escritura se confirma una vez que queda registrada en el log. Los datos se vuelcan al archivo en lotes combinados cuando hay inactividad (200 ms), cuando un registro tiene más de 1 s, cuando la caché está llena, en `fsync` y al salir.
- La capacidad del log es `max(size * 2, 256 KB)`.
- Si el cargador muere, el siguiente montaje reproduce los registros válidos e imprime una advertencia.
- Con `storage: ram`, el log vive en memoria, por lo que no hay recuperación tras un fallo.
- Mapear un archivo con `mmap` desactiva la caché para ese archivo, en todos los procesos del contenedor. Los enlaces duros y el envío de descriptores con `SCM_RIGHTS` escriben todo y desactivan la caché.
- Los procesos ven las escrituras de los demás, como en Linux. Un proceso a la vez retiene datos pendientes; otro que vaya a leer el volumen le pide que los escriba antes. `fork` escribe todo, y el siguiente proceso que escriba toma el turno. Mientras varios procesos usan el volumen a la vez, escriben directamente.
- Un proceso matado o detenido por una señal no pierde nada de lo que escribió. Solo la muerte del contenedor entero deja datos para la recuperación.

!!! note "No protege contra cortes de energía"
    El log hace posible la recuperación después de que el cargador muere. No protege contra un corte de energía.

### Capa de nombres

En un volumen con caché, un archivo creado con `open(O_CREAT)` nace solo en RAM. Llega al disco después de 1 s, cuando la caché se llena, en `fsync`, en `mmap`, al salir o en una operación basada en rutas. Un archivo temporal que se elimina antes nunca toca NTFS.

## Estructura de ELFO_HOME

`ELFO_HOME` es por defecto `%USERPROFILE%\.elfo`.

| Ruta | Contenido |
| --- | --- |
| `images\<name:tag>.tar` | Imágenes almacenadas. Los caracteres no seguros en nombres de archivo se escriben como `+`. Junto a cada tar: `.name` y `.meta` (ID y tamaño en caché). `<name:tag>.flat` es la copia descomprimida que se crea al ejecutar la imagen. |
| `volumes\<name>` | Datos de los volúmenes con nombre |
| `meta\volumes\<name>.json`, `meta\networks\<name>.json` | Metadatos de volúmenes y redes |
| `containers\<name>\` | `spec`, `state`, `log` (y `log.times`), `compose.json`, `layer.tar` y `layer.changes` (la capa escribible), `anon-volumes` (la lista de sus volúmenes anónimos) |
| `layers\` | lo que escribieron los contenedores en ejecución y aún no está en sus registros (fuera del AppContainer, donde está en la carpeta temporal del propio contenedor) |
| `run\<pid>` | Registro de los contenedores en ejecución |
| `projects\<project>\...` | Archivos que Compose materializa para configs y secrets dados como `content` o `environment` |
| `events.jsonl` | Registro de eventos |
| `auth.json` | Credenciales del registro |
| `tmp\` | Espacio temporal para las compilaciones |
