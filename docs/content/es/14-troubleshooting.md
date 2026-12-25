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

## Chromium y Playwright

Chromium sin ventana funciona, solo o con Playwright, siempre que se inicie como Docker lo exige:

```powershell
elfo run --rm mi-imagen-playwright chrome-headless-shell --no-sandbox --disable-gpu --dump-dom https://example.com
```

- `--no-sandbox` es obligatorio, como en Docker sin `--cap-add SYS_ADMIN` o `--security-opt seccomp=unconfined`: un contenedor no puede crear namespaces de usuario. Sin él, Chromium termina con `Running as root without --no-sandbox is not supported` o, con otro usuario, `No usable sandbox!`. Playwright ya pasa la opción, salvo que `chromiumSandbox` sea `true`. En Elfo esas dos opciones no hacen funcionar el sandbox.
- `/dev/shm` tiene 64 MiB. Para páginas pesadas use `--shm-size 1g`, `--ipc=host` o la opción `--disable-dev-shm-usage` de Chromium.
- Con `--memory`, dele 1 GB o más: los archivos que el contenedor escribe en su raíz también cuentan.
- Los mensajes sobre D-Bus, udev, `vaapi` y Bluetooth son normales en un contenedor, y Chromium continúa.

## Una syscall no está implementada

Elfo implementa una parte de la superficie de llamadas al sistema de Linux. Si un programa falla por una syscall o función que falta, consulta [Compatibilidad](compatibility.md). Usa `LOADER_TRACE` para ver la llamada que falla.

## Procesos huérfanos y registros obsoletos

- El Job Object termina todos los procesos de un contenedor cuando el job se cierra, así que los contenedores no deberían sobrevivir al cargador que los inició.
- Los registros en `ELFO_HOME\run\<pid>` de procesos que ya no existen se limpian la siguiente vez que Elfo lista los contenedores, y esos contenedores se registran con el código de salida 137.
- Si necesitas limpiar a mano, detén el contenedor con `elfo kill <name>` o `elfo rm -f <name>`.

## `fork` u `open` falla con "Cannot allocate memory"

Los procesos de un contenedor comparten un área de memoria de tamaño fijo para lo que todos ven (nombres de los archivos en RAM, archivos abiertos, sockets, procesos). Cuando se llena, `fork`, `open`, `mkdir`, `link`, `rename` y similares devuelven `ENOMEM` y el contenedor sigue en marcha; termine procesos o borre archivos para liberar espacio. Un proceso que muere dentro del cargador imprime su mensaje y termina como por `SIGABRT` (código de salida 134), sin detener a los demás.

## Antivirus

Elfo reescribe código máquina en memoria y ejecuta un manejador de excepciones vectorizado, lo que algunos productos de seguridad pueden marcar. Si un producto bloquea o ralentiza el cargador, agrega una exclusión para la carpeta que contiene `elfo.exe`. Es una precaución general; el repositorio no documenta ningún producto específico.

## Errores de memoria en el invitado

Un invitado que accede a memoria más allá del final de un archivo mapeado o fuera de cualquier mapeo recibe `SIGBUS` o `SIGSEGV`, como en Linux; sin manejador, muere con código de salida 135 o 139. Ejecuta con `LOADER_TRACE` para encontrar el acceso. En un contenedor con límite de memoria, un proceso que muere con 137 fue terminado por el OOM killer.

## Un contenedor no puede alcanzar otro servicio

- Los servicios deben compartir una red, y ninguno puede usar `network_mode: none`.
- Usa el nombre del servicio o un alias, no una IP: sin `ipv4_address`, el contenedor toma una dirección libre de la subred, que puede cambiar.
- Un servicio que no está escuchando produce "connection refused".
