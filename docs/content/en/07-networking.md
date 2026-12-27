---
title: Networking
section: Concepts
---

# Networking

Elfo does not create virtual network adapters. Guest sockets are real Winsock sockets. The loader translates ports and addresses, and carries the traffic between containers over the loopback: a container sees its own interfaces, addresses and routes, and the address of whoever talks to it.

## Ports

The guest sees its own port numbers, and Elfo maps them to host ports.

- A published port `8080:80` maps host port 8080 to guest port 80. The guest listens on 80, and `getsockname`, `accept` and `recvfrom` all report 80.
- An unpublished port gets a free port chosen by the system. It is reachable only by the container itself, through the guest port number.
- With `network_mode: host`, the guest uses host port numbers directly.

The guest-to-real table is kept in memory shared by the container's processes. The reverse table is kept by each process.

Port syntax accepts ranges, an address in front (`ip:host:guest`, `[::1]:host:guest`, `ip::guest`) and a protocol suffix `tcp`, `udp` or `sctp`. TCP and UDP are separate tables, and the address limits where the host port listens (`host_ip` in the long form). SCTP has ports of its own, apart from TCP's: publishing an `sctp` port serves other containers, which reach it through the gateway or the machine's addresses; Windows programs cannot speak SCTP, so no listener is made for them. In the long form, `mode`, `name` and `app_protocol` are accepted and ignored. `-P` publishes the image's `EXPOSE` ports and `expose` on free host ports.

Connecting works after many short connections to one address, as on Linux: Windows picks local ports in order, does not skip one still in `TIME_WAIT`, and runs out after about 16 thousand. In that case Elfo opens a new socket, binds a random port below Windows' range and connects again.

On the loopback, `connect` answers at once: a port with nobody listening is refused in about a millisecond (Windows would send the SYN again for 2 s), and a non-blocking socket is writable as soon as the call returns.

A TCP connection from a container to its own `127.0.0.1` or `::1` is carried over an `AF_UNIX` socket, which Windows moves several times faster than its TCP loopback. The program still sees TCP: the same addresses, options, `poll` events and resets. Published ports, other containers and the container's other addresses use TCP as usual.

## Network modes

| Mode | Behavior |
| --- | --- |
| default or `bridge` | An interface per network, with its address; the default `bridge` network is `172.17.0.0/16` |
| `host` | Guest ports are the host ports |
| `none` | Only `lo`: the loopback and the unspecified address work; anything else fails with `ENETUNREACH` |
| `internal` network | Reaches the containers of its networks and its gateway; anything beyond fails with `ENETUNREACH`. The AppContainer has only the `privateNetworkClientServer` capability |

A container whose networks are all internal publishes no ports. A service is treated as `internal` when all of its networks are internal. A service that names a network that is not declared is an error.

## Addresses and networks

Every container is on at least one network and takes an address from its subnet, as with Docker.

- `docker run` without `--network` uses the default `bridge` (`172.17.0.0/16`, gateway `.1`). A user-defined network without `--subnet` gets the next free pool (`172.18.0.0/16`, ...), and `--ipv6` without a subnet gets a `fd00::/8` one.
- Without a fixed address, a container takes the lowest free one of the subnet (`ip_range` narrows it; the gateway and `aux_addresses` are left alone). `--ip`, `--ip6`, `ipv4_address` and `ipv6_address` need a network created with a subnet, and an address in use is refused.
- IPv6 addresses work like IPv4 ones: containers reach each other through them, `accept` and `recvfrom` report them, and DNS answers `AAAA` for them.
- Each network is an interface (`eth0`, `eth1`, ..., or the name given with `interface_name` or `com.docker.network.endpoint.ifname`) with its MAC, MTU and link-local address. `ip addr`, `ip route`, `/proc/net/route`, `/proc/net/dev`, `/proc/net/if_inet6`, `/proc/net/ipv6_route` and `/sys/class/net` show them, with the bytes and packets the container's sockets sent and received.
- `/proc/net/tcp`, `tcp6`, `udp`, `udp6`, `unix` and `sock_diag` list the sockets of the network namespace with their queues, and TCP connections closed first stay 60 seconds in `TIME_WAIT`, so `netstat` and `ss` (busybox and iproute2) work, `-p` naming the processes of the container that hold each socket. With `network_mode: host` they list Windows' TCP and UDP sockets too. As on Linux, a port with a connection in `TIME_WAIT` can be bound again only if the connection and the new socket both have `SO_REUSEADDR` (or both `SO_REUSEPORT`).
- A port is taken as on Linux: `127.0.0.1:P` beside `0.0.0.0:P` in one container gives `EADDRINUSE`. TCP and UDP sockets of the same user that all set `SO_REUSEPORT` share a port, and so do UDP sockets with `SO_REUSEADDR`, in one container and across the containers of one network.
- The host reaches a container through its published ports, and the container sees the gateway as the caller.
- A container reaches the programs of the machine as on a Linux host: through its gateway and the machine's own addresses (those that listen on every address, not only on the loopback), and, with `network_mode: host`, on the loopback. `--add-host host.docker.internal:host-gateway` (or `extra_hosts`) names the default bridge's gateway. The sockets for this are made by the loader outside the AppContainer; Windows Firewall and its settings are not touched.
- `--network container:x` (the same as `--net`, the API's `HostConfig.NetworkMode` and Compose's `network_mode: container:x` or `service:x`) joins the network namespace of `x`: the two share the host name, the interfaces, `localhost` and the ports, and `/etc/hosts`, `/etc/hostname` and `/etc/resolv.conf` are the same files, so a write in one is seen in the other. A port that one of them listens on is taken in the others (`EADDRINUSE`), by the rules of Linux: sockets that all set `SO_REUSEPORT`, of the same user, share it, and so do UDP sockets with `SO_REUSEADDR`. When `x` stops or starts again, the one that joined it keeps only its loopback until it is started again, as with Docker, and lets go of the published ports it was listening on. `inspect` shows `container:<id of x>`. `x` must be running when the container starts, and `-p`, `-P`, `--expose`, `--hostname`, `--dns`, `--add-host`, `--mac-address`, `--link`, `--ip` and `--network-alias` are refused with Docker's messages. A port that a program of the joined container listens on is reached on the port `x` publishes for it.
- `ping` and `ping6` work, with datagram ICMP sockets and with raw ones (`NET_RAW`, dropped with `--cap-drop`). Containers and gateways are answered by the loader; other destinations are asked through Windows' ICMP functions, which need no administrator. An answer carries Windows' time to live (not reported over IPv6, where 64 stands), and a raw socket sends echo requests only.

A connection to a container's address is routed to the real host port that it listens on. The mapping lives in a shared section named `Local\elfo-net-<hash>`. A port with nobody listening is refused, an unused address of the subnet is unreachable (`EHOSTUNREACH`), and containers that share no network do not reach each other.

## Name resolution

In a container, Elfo mounts its own `/etc/hosts`, `/etc/hostname` and `/etc/resolv.conf` over whatever the image brings, as Docker does. Without `hostname`, a container's hostname is its short id.

- On user-defined networks, `/etc/resolv.conf` points to the embedded DNS server, `127.0.0.11`. It answers `A`, `AAAA` and `PTR` for container names, service names, aliases and ids of the peers on shared networks, and passes other names to the `dns` servers or the host's. It answers over UDP and TCP (a UDP answer that does not fit comes truncated).
- `/etc/hosts` is as Docker writes it: the loopback and multicast lines, `extra_hosts`, and one line with the hostname for each of the container's addresses. Other containers are not listed: their names come from DNS.
- On the default `bridge` there are no names, as in Docker: only `--link` adds them, as lines of `/etc/hosts`. On a user-defined network, `--link` and Compose `links` add an alias in DNS.

## Compose example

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

Here `web` resolves `db` to its address on `back` and connects to it; the host reaches `web` on port 8080.

## Docker network commands

`network create`, `ls`, `inspect`, `rm`, `connect`, `disconnect` and `prune` work and keep their data under `ELFO_HOME\meta\networks`. `create` takes `--driver`, `--subnet`, `--gateway`, `--ip-range`, `--aux-address`, `--ipv6`, `--ipv4=false`, `--internal`, `--attachable`, `--label` and `-o`; Compose `ipam.config` and `enable_ipv6` do the same. Overlapping subnets are refused.

| Driver | Behavior |
| --- | --- |
| `bridge` | The default |
| `macvlan`, `ipvlan` | Containers have their own addresses and publish no ports. `parent`, `macvlan_mode`, `ipvlan_mode` and `ipvlan_flag` are checked; the `private` and `vepa` modes keep the containers from each other |
| `host`, `null` | Only the predefined `host` and `none` networks |
| `overlay` | Docker's error for a node that is not a swarm manager |

`network connect` takes `--ip`, `--ip6`, `--link-local-ip`, `--link`, `--alias` and `--driver-opt`. Of the driver options (`-o`, Compose `driver_opts`), `enable_icc=false` keeps the containers from reaching each other, `enable_ip_masquerade=false` keeps them from the outside, `host_binding_ipv4` sets where ports without an address listen, `com.docker.network.driver.mtu` sets the MTU and `com.docker.network.container_iface_prefix` the interface name. Per endpoint, `com.docker.network.endpoint.ifname` and `com.docker.network.endpoint.sysctls` work. The others are only recorded.

## Limits

- SCTP (one-to-one and one-to-many sockets, with message boundaries, streams and payload protocol, shared with forked processes) works between processes and containers. `sctp_getpaddrs`, `sctp_getladdrs`, `SCTP_STATUS` and the peer address options answer as on Linux, and an association between endpoints on several networks has one path per address: heartbeats watch them, data moves to another when one is lost, and `sctp_bindx`, `sctp_connectx` and the notifications of address changes work.
- `macvlan` and `ipvlan` containers are reached only by containers of this computer: putting them on the physical network would need a network adapter driver in Windows.
- With `network_mode: host`, `netlink` and `/proc/net` show the host's adapters; Windows' own sockets are listed without their owners or queues. `/proc/<pid>/fd` of another process lists only its sockets. Windows does not say how many connections wait to be accepted, so a listener with any shows 1.
