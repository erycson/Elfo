---
title: Redes
section: Conceptos
---

# Redes

Elfo no crea adaptadores de red virtuales. Los sockets del invitado son sockets Winsock reales. El cargador traduce los puertos y enruta el tráfico entre contenedores mediante direcciones loopback virtuales.

## Puertos

El invitado ve sus propios números de puerto, y Elfo los asigna a puertos del host.

- Un puerto publicado `8080:80` asigna el puerto 8080 del host al puerto 80 del invitado. El invitado escucha en el 80, y `getsockname`, `accept` y `recvfrom` informan 80.
- Un puerto no publicado recibe un puerto libre elegido por el sistema. Solo es accesible para el propio contenedor, mediante el número de puerto del invitado.
- Con `network_mode: host`, el invitado usa directamente los números de puerto del host.

La tabla de puerto del invitado a puerto real está en la memoria compartida por los procesos del contenedor. La tabla inversa la guarda cada proceso.

La sintaxis de puertos admite rangos, una dirección al frente (`ip:host:guest`, `[::1]:host:guest`, `ip::guest`) y un sufijo de protocolo `tcp`, `udp` o `sctp`. TCP y UDP son tablas separadas, y la dirección limita dónde escucha el puerto del host (`host_ip` en la forma larga). `sctp` se publica como TCP. En la forma larga, `mode`, `name` y `app_protocol` se aceptan y se ignoran. `-P` publica los puertos `EXPOSE` de la imagen y los de `expose` en puertos libres del host.

Conectar sigue funcionando tras muchas conexiones cortas a la misma dirección, como en Linux: Windows elige los puertos locales en orden, no salta uno que sigue en `TIME_WAIT` y se queda sin puertos tras unos 16 mil. En ese caso Elfo abre un socket nuevo, lo enlaza a un puerto aleatorio por debajo del rango de Windows y vuelve a conectar.

En loopback, `connect` responde al instante: un puerto sin nadie escuchando se rechaza en cerca de un milisegundo (Windows reenviaría el SYN durante 2 s), y un socket no bloqueante ya se puede escribir cuando la llamada retorna.

Una conexión TCP de un contenedor a su propio `127.0.0.1` o `::1` viaja por un socket `AF_UNIX`, que Windows mueve varias veces más rápido que su loopback TCP. El programa sigue viendo TCP: las mismas direcciones, opciones, eventos de `poll` y resets. Los puertos publicados, otros contenedores y las demás direcciones del contenedor usan TCP como siempre.

## Modos de red

| Modo | Comportamiento |
| --- | --- |
| por defecto o `bridge` | Red normal mediante Winsock, con la red del proyecto descrita más abajo |
| `host` | Los puertos del invitado son los puertos del host |
| `none` | Cerrada: solo funcionan loopback y la dirección no especificada; cualquier otra falla con `ENETUNREACH` |
| red `internal` | El mismo comportamiento cerrado, con solo la capacidad `privateNetworkClientServer` |

Un servicio se trata como `internal` cuando todas sus redes son internas. Un servicio que nombra una red que no está declarada es un error.

## Redes de proyecto y direcciones virtuales

Los servicios de un proyecto de Compose (y los contenedores que comparten una red de usuario) se alcanzan entre sí mediante direcciones con la forma `127.77.0.n`.

- En un proyecto de Compose, `n` es la posición del servicio en el archivo, empezando en 1. Un proyecto puede tener como máximo 250 servicios.
- En los contenedores de `run` en redes de usuario, cada contenedor recibe un índice de 1 a 250, guardado como `index` en su spec. Como máximo puede haber 250 contenedores en redes a la vez.

Una conexión a `127.77.0.n:port` se enruta al puerto real del host que el servicio publicó. La asignación vive en una sección compartida llamada `Local\elfo-net-<hash of the project>` con 2048 entradas. Si el servicio de destino no está escuchando, la conexión va al puerto 1 y es rechazada, que es lo que el llamador espera.

## Resolución de nombres

En un contenedor, Elfo monta sus propios `/etc/hosts`, `/etc/hostname` y `/etc/resolv.conf` sobre lo que traiga la imagen, como hace Docker. Sin `hostname`, el nombre de host del contenedor es su id corto.

- `/etc/hosts` asigna estos nombres a `127.77.0.n` para los servicios que comparten una red (nunca para `network_mode: none`): el nombre del servicio, sus `aliases` y `container_name`. Un servicio puede alcanzarse a sí mismo por nombre. Se agregan las entradas de `extra_hosts`.
- Para los contenedores de `run`, `hosts_of` calcula el nombre del contenedor, el id de 12 caracteres y los alias de red de los pares en ejecución en las redes compartidas. La lista se escribe en `elfo-hosts-<pid>.txt` en la carpeta de control del contenedor (líneas de `ip<TAB>name`), y el hilo de control actualiza `/etc/hosts` mientras el contenedor se ejecuta.
- `/etc/resolv.conf` usa los servidores DNS del host (como máximo 3), a menos que se defina `dns` o `dns_search`.

## Ejemplo de Compose

```yaml
services:
  db:
    image: db.tar
    networks: [back]
  web:
    image: web.tar
    ports: ["8080:80"]
    networks:
      back:
        aliases: [site]
networks:
  back: {}
```

Aquí `web` resuelve `db` a una dirección `127.77.0.n` y se conecta a ella; el host accede a `web` en el puerto 8080.

## Comandos de red de Docker

Existen `network create`, `ls`, `inspect`, `rm`, `connect`, `disconnect` y `prune`, y guardan metadatos en `ELFO_HOME\meta\networks`. `--subnet` y `--gateway` (`ipam.config` en Compose) se guardan y `inspect` los muestra. Solo existe el controlador `bridge` (`local` también se acepta); los demás son un error.

`network connect` acepta `--ip`, `--link-local-ip`, `--link` y `--alias`; como en Docker, `--ip` exige una red creada con `--subnet`. De las opciones de bridge (`-o`, `driver_opts` de Compose), `enable_icc=false` impide que los contenedores se alcancen, `enable_ip_masquerade=false` impide el acceso al exterior y `host_binding_ipv4` define dónde escuchan los puertos sin dirección; las demás solo se registran. `--ip6` aparece en `inspect`, pero no se enruta.

## Límites

- `sctp` se trata como TCP.
- El puerto 1 hace las veces de "no está escuchando".
- Se respeta una dirección fija (`--ip`, `ipv4_address`) en una red definida por el usuario; sin ella, los contenedores se alcanzan en `127.77.0.n`. Las subredes no se imponen.
- `netlink` muestra `lo` y la `eth0` propia del contenedor, con su dirección y MAC; con `network_mode: host`, muestra los adaptadores del host.
