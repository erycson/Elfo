---
title: Networking
section: Concepts
---

# Networking

Elfo does not create virtual network adapters. Guest sockets are real Winsock sockets. The loader translates ports, and it routes traffic between containers through virtual loopback addresses.

## Ports

The guest sees its own port numbers, and Elfo maps them to host ports.

- A published port `8080:80` maps host port 8080 to guest port 80. The guest listens on 80, and `getsockname`, `accept` and `recvfrom` all report 80.
- An unpublished port gets a free port chosen by the system. It is reachable only by the container itself, through the guest port number.
- With `network_mode: host`, the guest uses host port numbers directly.

The guest-to-real table is kept in memory shared by the container's processes. The reverse table is kept by each process.

Port syntax accepts ranges, an address in front (`ip:host:guest`, `[::1]:host:guest`, `ip::guest`) and a protocol suffix `tcp`, `udp` or `sctp`. TCP and UDP are separate tables, and the address limits where the host port listens (`host_ip` in the long form). `sctp` is published as TCP. In the long form, `mode`, `name` and `app_protocol` are accepted and ignored. `-P` publishes the image's `EXPOSE` ports and `expose` on free host ports.

Connecting works after many short connections to one address, as on Linux: Windows picks local ports in order, does not skip one still in `TIME_WAIT`, and runs out after about 16 thousand. In that case Elfo opens a new socket, binds a random port below Windows' range and connects again.

On the loopback, `connect` answers at once: a port with nobody listening is refused in about a millisecond (Windows would send the SYN again for 2 s), and a non-blocking socket is writable as soon as the call returns.

A TCP connection from a container to its own `127.0.0.1` or `::1` is carried over an `AF_UNIX` socket, which Windows moves several times faster than its TCP loopback. The program still sees TCP: the same addresses, options, `poll` events and resets. Published ports, other containers and the container's other addresses use TCP as usual.

## Network modes

| Mode | Behavior |
| --- | --- |
| default or `bridge` | Normal networking through Winsock, with the project network described below |
| `host` | Guest ports are the host ports |
| `none` | Closed: only loopback and the unspecified address work; anything else fails with `ENETUNREACH` |
| `internal` network | Same closed behavior, with only the `privateNetworkClientServer` capability |

A service is treated as `internal` when all of its networks are internal. A service that names a network that is not declared is an error.

## Project networks and virtual addresses

Services of a Compose project (and containers that share a user network) reach each other through addresses of the form `127.77.0.n`.

- In a Compose project, `n` is the service's position in the file, starting at 1. A project can have at most 250 services.
- For `run` containers on user networks, each container receives an index from 1 to 250, saved as `index` in its spec. At most 250 containers can be on networks at once.

A connection to `127.77.0.n:port` is routed to the real host port that the service published. The mapping lives in a shared section named `Local\elfo-net-<hash of the project>` with 2048 entries. If the target service is not listening, the connection goes to port 1 and is refused, which is what the caller expects.

## Name resolution

In a container, Elfo mounts its own `/etc/hosts`, `/etc/hostname` and `/etc/resolv.conf` over whatever the image brings, as Docker does. Without `hostname`, a container's hostname is its short id.

- `/etc/hosts` maps these names to `127.77.0.n` for services sharing a network (never for `network_mode: none`): the service name, its `aliases`, and `container_name`. A service can reach itself by name. `extra_hosts` entries are added.
- For `run` containers, `hosts_of` computes the container name, the 12-character id and the network aliases of the running peers on shared networks. The list is written to `elfo-hosts-<pid>.txt` in the container's control folder (lines of `ip<TAB>name`), and the control thread refreshes `/etc/hosts` while the container runs.
- `/etc/resolv.conf` uses the host's DNS servers (at most 3), unless `dns` or `dns_search` is set.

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

Here `web` resolves `db` to a `127.77.0.n` address and connects to it; the host reaches `web` on port 8080.

## Docker network commands

`network create`, `ls`, `inspect`, `rm`, `connect`, `disconnect` and `prune` exist and store metadata under `ELFO_HOME\meta\networks`. `--subnet` and `--gateway` (Compose `ipam.config`) are stored and shown by `inspect`. Only the `bridge` driver exists (`local` is also accepted); other drivers are an error.

`network connect` takes `--ip`, `--link-local-ip`, `--link` and `--alias`; as with Docker, `--ip` needs a network created with `--subnet`. Of the bridge options (`-o`, Compose `driver_opts`), `enable_icc=false` keeps the containers from reaching each other, `enable_ip_masquerade=false` keeps them from the outside and `host_binding_ipv4` sets where ports without an address listen; the others are only recorded. `--ip6` is shown by `inspect` but not routed.

## Limits

- `sctp` is treated as TCP.
- Port 1 stands in for "not listening".
- A fixed address (`--ip`, `ipv4_address`) on a user-defined network is honored; without one, containers reach each other at `127.77.0.n`. Subnets are not enforced.
- `netlink` shows `lo` and the container's own `eth0`, with its address and MAC; with `network_mode: host`, it shows the host's adapters.
