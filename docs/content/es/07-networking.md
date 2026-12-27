---
title: Redes
section: Conceptos
---

# Redes

Elfo no crea adaptadores de red virtuales. Los sockets del invitado son sockets Winsock reales. El cargador traduce puertos y direcciones y lleva el tráfico entre contenedores por el loopback: el contenedor ve sus propias interfaces, direcciones y rutas, y la dirección de quien le habla.

## Puertos

El invitado ve sus propios números de puerto, y Elfo los asigna a puertos del host.

- Un puerto publicado `8080:80` asigna el puerto 8080 del host al puerto 80 del invitado. El invitado escucha en el 80, y `getsockname`, `accept` y `recvfrom` informan 80.
- Un puerto no publicado recibe un puerto libre elegido por el sistema. Solo es accesible para el propio contenedor, mediante el número de puerto del invitado.
- Con `network_mode: host`, el invitado usa directamente los números de puerto del host.

La tabla de puerto del invitado a puerto real está en la memoria compartida por los procesos del contenedor. La tabla inversa la guarda cada proceso.

La sintaxis de puertos admite rangos, una dirección al frente (`ip:host:guest`, `[::1]:host:guest`, `ip::guest`) y un sufijo de protocolo `tcp`, `udp` o `sctp`. TCP y UDP son tablas separadas, y la dirección limita dónde escucha el puerto del host (`host_ip` en la forma larga). SCTP tiene puertos propios, aparte de los de TCP: publicar un puerto `sctp` atiende a otros contenedores, que lo alcanzan por la puerta de enlace o las direcciones de la máquina; los programas de Windows no hablan SCTP, así que no se crea nada para ellos. En la forma larga, `mode`, `name` y `app_protocol` se aceptan y se ignoran. `-P` publica los puertos `EXPOSE` de la imagen y los de `expose` en puertos libres del host.

Conectar sigue funcionando tras muchas conexiones cortas a la misma dirección, como en Linux: Windows elige los puertos locales en orden, no salta uno que sigue en `TIME_WAIT` y se queda sin puertos tras unos 16 mil. En ese caso Elfo abre un socket nuevo, lo enlaza a un puerto aleatorio por debajo del rango de Windows y vuelve a conectar.

En loopback, `connect` responde al instante: un puerto sin nadie escuchando se rechaza en cerca de un milisegundo (Windows reenviaría el SYN durante 2 s), y un socket no bloqueante ya se puede escribir cuando la llamada retorna.

Una conexión TCP de un contenedor a su propio `127.0.0.1` o `::1` viaja por un socket `AF_UNIX`, que Windows mueve varias veces más rápido que su loopback TCP. El programa sigue viendo TCP: las mismas direcciones, opciones, eventos de `poll` y resets. Los puertos publicados, otros contenedores y las demás direcciones del contenedor usan TCP como siempre.

## Modos de red

| Modo | Comportamiento |
| --- | --- |
| predeterminado o `bridge` | Una interfaz por red, con su dirección; la red `bridge` predeterminada es `172.17.0.0/16` |
| `host` | Los puertos del invitado son los puertos del host |
| `none` | Solo `lo`: funcionan el loopback y la dirección no especificada; lo demás falla con `ENETUNREACH` |
| red `internal` | Llega a los contenedores de sus redes y a su puerta de enlace; lo que está más allá falla con `ENETUNREACH`. El AppContainer solo tiene la capacidad `privateNetworkClientServer` |

Un contenedor cuyas redes son todas internas no publica puertos. Un servicio se trata como `internal` cuando todas sus redes son internas. Un servicio que nombra una red que no está declarada es un error.

## Direcciones y redes

Todo contenedor está en al menos una red y toma una dirección de su subred, como en Docker.

- `docker run` sin `--network` usa la `bridge` predeterminada (`172.17.0.0/16`, puerta de enlace `.1`). Una red del usuario sin `--subnet` recibe el siguiente bloque libre (`172.18.0.0/16`, ...), y `--ipv6` sin subred recibe una de `fd00::/8`.
- Sin dirección fija, el contenedor toma la menor libre de la subred (`ip_range` la acota; la puerta de enlace y los `aux_addresses` quedan fuera). `--ip`, `--ip6`, `ipv4_address` e `ipv6_address` necesitan una red creada con subred, y una dirección en uso se rechaza.
- Las direcciones IPv6 funcionan como las IPv4: los contenedores se alcanzan por ellas, `accept` y `recvfrom` las informan y el DNS responde `AAAA`.
- Cada red es una interfaz (`eth0`, `eth1`, ..., o el nombre dado por `interface_name` o `com.docker.network.endpoint.ifname`) con su MAC, MTU y dirección link-local. `ip addr`, `ip route`, `/proc/net/route`, `/proc/net/dev`, `/proc/net/if_inet6`, `/proc/net/ipv6_route` y `/sys/class/net` las muestran, con los bytes y paquetes que enviaron y recibieron los sockets del contenedor.
- `/proc/net/tcp`, `tcp6`, `udp`, `udp6`, `unix` y `sock_diag` listan los sockets del espacio de nombres de red con sus colas, y las conexiones TCP cerradas primero quedan 60 segundos en `TIME_WAIT`, así que `netstat` y `ss` (busybox e iproute2) funcionan, y `-p` nombra los procesos del contenedor que tienen cada socket. Con `network_mode: host` listan también los sockets TCP y UDP de Windows. Como en Linux, un puerto con una conexión en `TIME_WAIT` solo admite otro `bind` si la conexión y el socket nuevo tienen `SO_REUSEADDR` (o ambos `SO_REUSEPORT`).
- Un puerto queda ocupado como en Linux: `127.0.0.1:P` junto a `0.0.0.0:P` en un mismo contenedor da `EADDRINUSE`. Los sockets TCP y UDP del mismo usuario que activan todos `SO_REUSEPORT` comparten un puerto, y también los sockets UDP con `SO_REUSEADDR`, en un contenedor y entre los contenedores de una red.
- El host llega al contenedor por sus puertos publicados, y el contenedor ve la puerta de enlace como quien llama.
- Un contenedor llega a los programas de la máquina como en un host Linux: por su puerta de enlace y las direcciones de la propia máquina (los que escuchan en todas las direcciones, no solo en loopback) y, con `network_mode: host`, por loopback. `--add-host host.docker.internal:host-gateway` (o `extra_hosts`) da nombre a la puerta de enlace del bridge por defecto. Los sockets para esto los crea el loader fuera del AppContainer; no se toca el Firewall de Windows ni su configuración.
- `--network container:x` (lo mismo que `--net`, el `HostConfig.NetworkMode` de la API y el `network_mode: container:x` o `service:x` de Compose) entra en el espacio de nombres de red de `x`: los dos comparten el nombre de host, las interfaces, `localhost` y los puertos, y `/etc/hosts`, `/etc/hostname` y `/etc/resolv.conf` son los mismos archivos: lo que uno escribe el otro lo ve. Un puerto en el que escucha uno de ellos está ocupado para los demás (`EADDRINUSE`), según las reglas de Linux: los sockets que activan todos `SO_REUSEPORT`, del mismo usuario, lo comparten, y también los sockets UDP con `SO_REUSEADDR`. Cuando `x` se detiene o vuelve a iniciarse, el que entró se queda solo con el loopback hasta que se vuelve a iniciar, como en Docker, y suelta los puertos publicados en los que escuchaba. `inspect` muestra `container:<id de x>`. `x` debe estar en ejecución cuando el contenedor se inicia, y `-p`, `-P`, `--expose`, `--hostname`, `--dns`, `--add-host`, `--mac-address`, `--link`, `--ip` y `--network-alias` se rechazan con los mensajes de Docker. A un puerto en el que escucha un programa del contenedor que entró se llega por el puerto que `x` publica para él.
- `ping` y `ping6` funcionan, con sockets ICMP de datagrama y raw (`NET_RAW`, retirada con `--cap-drop`). Contenedores y puertas de enlace los responde el loader; los demás destinos se consultan con las funciones ICMP de Windows, que no requieren administrador. La respuesta trae el tiempo de vida que da Windows (en IPv6 no lo da, y queda 64), y un socket raw solo envía peticiones de eco.

Una conexión a la dirección de un contenedor se lleva al puerto real del host en el que escucha. El mapa está en una sección compartida llamada `Local\elfo-net-<hash>`. Un puerto sin nadie escuchando se rechaza, una dirección sin uso de la subred es inalcanzable (`EHOSTUNREACH`) y los contenedores sin red en común no se alcanzan.

## Resolución de nombres

En un contenedor, Elfo monta su propio `/etc/hosts`, `/etc/hostname` y `/etc/resolv.conf` sobre lo que traiga la imagen, como Docker. Sin `hostname`, el nombre del contenedor es su id corto.

- En las redes del usuario, `/etc/resolv.conf` apunta al servidor DNS integrado, `127.0.0.11`. Responde `A`, `AAAA` y `PTR` para nombres de contenedores, de servicios, alias e ids de los pares en redes compartidas, y pasa los demás nombres a los servidores de `dns` o a los del host. Responde por UDP y TCP (una respuesta que no cabe en UDP llega truncada).
- `/etc/hosts` es como lo escribe Docker: las líneas de loopback y multicast, `extra_hosts` y una línea con el nombre del contenedor por cada dirección suya. Los demás contenedores no se listan: sus nombres vienen del DNS.
- En la `bridge` predeterminada no hay nombres, como en Docker: solo `--link` los añade, como líneas de `/etc/hosts`. En una red del usuario, `--link` y `links` de Compose añaden un alias en el DNS.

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

Aquí `web` resuelve `db` a su dirección en `back` y se conecta; el host llega a `web` por el puerto 8080.

## Comandos de red de Docker

`network create`, `ls`, `inspect`, `rm`, `connect`, `disconnect` y `prune` funcionan y guardan sus datos en `ELFO_HOME\meta\networks`. `create` acepta `--driver`, `--subnet`, `--gateway`, `--ip-range`, `--aux-address`, `--ipv6`, `--ipv4=false`, `--internal`, `--attachable`, `--label` y `-o`; `ipam.config` y `enable_ipv6` de Compose hacen lo mismo. Las subredes solapadas se rechazan.

| Driver | Comportamiento |
| --- | --- |
| `bridge` | El predeterminado |
| `macvlan`, `ipvlan` | Los contenedores tienen direcciones propias y no publican puertos. Se comprueban `parent`, `macvlan_mode`, `ipvlan_mode` e `ipvlan_flag`; los modos `private` y `vepa` aíslan los contenedores entre sí |
| `host`, `null` | Solo las redes predefinidas `host` y `none` |
| `overlay` | El error de Docker para un nodo que no es administrador de swarm |

`network connect` acepta `--ip`, `--ip6`, `--link-local-ip`, `--link`, `--alias` y `--driver-opt`. De las opciones de driver (`-o`, `driver_opts` de Compose), `enable_icc=false` impide que los contenedores se alcancen, `enable_ip_masquerade=false` les impide salir, `host_binding_ipv4` fija dónde escuchan los puertos sin dirección, `com.docker.network.driver.mtu` fija el MTU y `com.docker.network.container_iface_prefix` el nombre de las interfaces. Por endpoint funcionan `com.docker.network.endpoint.ifname` y `com.docker.network.endpoint.sysctls`. Las demás solo se registran.

## Límites

- SCTP (sockets uno a uno y uno a muchos, con límites de mensaje, flujos y protocolo de carga, compartidos con los procesos creados por fork) funciona entre procesos y contenedores. `sctp_getpaddrs`, `sctp_getladdrs`, `SCTP_STATUS` y las opciones de dirección del par responden como en Linux, y una asociación entre extremos en varias redes tiene un camino por dirección: los heartbeats los vigilan, los datos pasan a otro cuando uno se pierde, y `sctp_bindx`, `sctp_connectx` y las notificaciones de cambio de dirección funcionan.
- A los contenedores `macvlan` e `ipvlan` solo llegan los contenedores de este equipo: ponerlos en la red física necesitaría un controlador de adaptador de red en Windows.
- Con `network_mode: host`, `netlink` y `/proc/net` muestran los adaptadores del host; los sockets del propio Windows aparecen sin dueño ni colas. `/proc/<pid>/fd` de otro proceso lista solo sus sockets. Windows no dice cuántas conexiones esperan ser aceptadas, así que un socket en escucha con alguna muestra 1.
