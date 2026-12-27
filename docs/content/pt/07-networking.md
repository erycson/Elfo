---
title: Rede
section: Conceitos
---

# Rede

O Elfo não cria adaptadores de rede virtuais. Os sockets do convidado são sockets Winsock de verdade. O carregador traduz portas e endereços e leva o tráfego entre contêineres pelo loopback: o contêiner vê as próprias interfaces, endereços e rotas, e o endereço de quem fala com ele.

## Portas

O convidado enxerga seus próprios números de porta, e o Elfo os mapeia para portas do host.

- Uma porta publicada `8080:80` mapeia a porta 8080 do host para a porta 80 do convidado. O convidado escuta na 80, e `getsockname`, `accept` e `recvfrom` reportam todos 80.
- Uma porta não publicada recebe uma porta livre escolhida pelo sistema. Ela só é alcançável pelo próprio contêiner, por meio do número de porta do convidado.
- Com `network_mode: host`, o convidado usa diretamente os números de porta do host.

A tabela de porta do convidado para porta real fica na memória compartilhada pelos processos do contêiner. A tabela reversa fica em cada processo.

A sintaxe de portas aceita intervalos, um endereço na frente (`ip:host:guest`, `[::1]:host:guest`, `ip::guest`) e um sufixo de protocolo `tcp`, `udp` ou `sctp`. TCP e UDP são tabelas separadas, e o endereço limita onde a porta do host escuta (`host_ip` na forma longa). SCTP tem portas próprias, separadas das do TCP: publicar uma porta `sctp` atende outros contêineres, que a alcançam pelo gateway ou pelos endereços da máquina; programas do Windows não falam SCTP, então nada é criado para eles. Na forma longa, `mode`, `name` e `app_protocol` são aceitos e ignorados. `-P` publica as portas `EXPOSE` da imagem e as de `expose` em portas livres do host.

Conectar continua funcionando depois de muitas conexões curtas ao mesmo endereço, como no Linux: o Windows escolhe as portas locais em sequência, não pula uma que ainda está em `TIME_WAIT` e fica sem portas após cerca de 16 mil. Nesse caso o Elfo abre um socket novo, liga-o a uma porta aleatória abaixo da faixa do Windows e conecta de novo.

No loopback, o `connect` responde na hora: uma porta sem ninguém escutando é recusada em cerca de um milissegundo (o Windows reenviaria o SYN por 2 s), e um socket não bloqueante já está gravável quando a chamada retorna.

Uma conexão TCP de um contêiner para o próprio `127.0.0.1` ou `::1` trafega por um socket `AF_UNIX`, que o Windows move várias vezes mais rápido que o loopback TCP. O programa continua vendo TCP: os mesmos endereços, opções, eventos de `poll` e resets. Portas publicadas, outros contêineres e os demais endereços do contêiner usam TCP como de costume.

## Modos de rede

| Modo | Comportamento |
| --- | --- |
| padrão ou `bridge` | Uma interface por rede, com o seu endereço; a rede `bridge` padrão é `172.17.0.0/16` |
| `host` | As portas do convidado são as portas do host |
| `none` | Só `lo`: o loopback e o endereço não especificado funcionam; o resto falha com `ENETUNREACH` |
| rede `internal` | Alcança os contêineres das suas redes e o seu gateway; o que está além falha com `ENETUNREACH`. O AppContainer tem apenas a capacidade `privateNetworkClientServer` |

Um contêiner cujas redes são todas internas não publica portas. Um serviço é tratado como `internal` quando todas as suas redes são internas. Um serviço que cita uma rede não declarada é um erro.

## Endereços e redes

Todo contêiner está em pelo menos uma rede e recebe um endereço da sub-rede dela, como no Docker.

- `docker run` sem `--network` usa a `bridge` padrão (`172.17.0.0/16`, gateway `.1`). Uma rede do usuário sem `--subnet` recebe o próximo bloco livre (`172.18.0.0/16`, ...), e `--ipv6` sem sub-rede recebe uma de `fd00::/8`.
- Sem endereço fixo, o contêiner recebe o menor livre da sub-rede (`ip_range` restringe; o gateway e os `aux_addresses` ficam de fora). `--ip`, `--ip6`, `ipv4_address` e `ipv6_address` exigem uma rede criada com sub-rede, e um endereço em uso é recusado.
- Endereços IPv6 funcionam como os IPv4: os contêineres se alcançam por eles, `accept` e `recvfrom` os informam e o DNS responde `AAAA`.
- Cada rede é uma interface (`eth0`, `eth1`, ..., ou o nome dado por `interface_name` ou `com.docker.network.endpoint.ifname`) com MAC, MTU e endereço link-local. `ip addr`, `ip route`, `/proc/net/route`, `/proc/net/dev`, `/proc/net/if_inet6`, `/proc/net/ipv6_route` e `/sys/class/net` as mostram, com os bytes e pacotes que os sockets do contêiner enviaram e receberam.
- `/proc/net/tcp`, `tcp6`, `udp`, `udp6`, `unix` e `sock_diag` listam os sockets do namespace de rede com suas filas, e conexões TCP fechadas primeiro ficam 60 segundos em `TIME_WAIT`, então `netstat` e `ss` (busybox e iproute2) funcionam, com `-p` nomeando os processos do contêiner que têm cada socket. Com `network_mode: host` eles também listam os sockets TCP e UDP do Windows. Como no Linux, uma porta com uma conexão em `TIME_WAIT` só pode ser usada de novo no `bind` se a conexão e o novo socket tiverem `SO_REUSEADDR` (ou ambos `SO_REUSEPORT`).
- Uma porta fica ocupada como no Linux: `127.0.0.1:P` ao lado de `0.0.0.0:P` no mesmo contêiner dá `EADDRINUSE`. Sockets TCP e UDP do mesmo usuário que ligam todos `SO_REUSEPORT` compartilham uma porta, e também sockets UDP com `SO_REUSEADDR`, em um contêiner e entre os contêineres de uma rede.
- O host alcança o contêiner pelas portas publicadas, e o contêiner vê o gateway como quem chamou.
- Um contêiner alcança os programas da máquina como em um host Linux: pelo gateway e pelos endereços da própria máquina (os que escutam em todos os endereços, não só no loopback) e, com `network_mode: host`, pelo loopback. `--add-host host.docker.internal:host-gateway` (ou `extra_hosts`) dá nome ao gateway da bridge padrão. Os sockets para isso são criados pelo loader fora do AppContainer; o Firewall do Windows e suas configurações não são alterados.
- `--network container:x` (o mesmo que `--net`, o `HostConfig.NetworkMode` da API e o `network_mode: container:x` ou `service:x` do Compose) entra no namespace de rede de `x`: os dois compartilham o nome do host, as interfaces, o `localhost` e as portas, e o `/etc/hosts`, o `/etc/hostname` e o `/etc/resolv.conf` são os mesmos arquivos: o que um escreve o outro vê. Uma porta em que um deles escuta está ocupada para os outros (`EADDRINUSE`), pelas regras do Linux: sockets que ligam todos `SO_REUSEPORT`, do mesmo usuário, a compartilham, e também sockets UDP com `SO_REUSEADDR`. Quando `x` para ou inicia de novo, quem entrou fica só com o loopback até ser iniciado de novo, como no Docker, e solta as portas publicadas em que escutava. O `inspect` mostra `container:<id de x>`. `x` precisa estar em execução quando o contêiner inicia, e `-p`, `-P`, `--expose`, `--hostname`, `--dns`, `--add-host`, `--mac-address`, `--link`, `--ip` e `--network-alias` são recusados com as mensagens do Docker. Uma porta em que um programa do contêiner que entrou escuta é alcançada pela porta que `x` publica para ela.
- `ping` e `ping6` funcionam, com sockets ICMP de datagrama e raw (`NET_RAW`, retirada com `--cap-drop`). Contêineres e gateways são respondidos pelo loader; os outros destinos são consultados pelas funções de ICMP do Windows, que não exigem administrador. A resposta traz o tempo de vida informado pelo Windows (não informado no IPv6, onde fica 64), e um socket raw só envia pedidos de eco.

Uma conexão para o endereço de um contêiner é levada à porta real do host em que ele escuta. O mapa fica numa seção compartilhada chamada `Local\elfo-net-<hash>`. Uma porta sem ninguém escutando é recusada, um endereço sem uso da sub-rede é inalcançável (`EHOSTUNREACH`) e contêineres sem rede em comum não se alcançam.

## Resolução de nomes

No contêiner, o Elfo monta o próprio `/etc/hosts`, `/etc/hostname` e `/etc/resolv.conf` por cima do que a imagem traz, como o Docker. Sem `hostname`, o nome do contêiner é o id curto.

- Nas redes do usuário, `/etc/resolv.conf` aponta para o servidor DNS embutido, `127.0.0.11`. Ele responde `A`, `AAAA` e `PTR` para nomes de contêineres, de serviços, aliases e ids dos pares em redes compartilhadas, e repassa os outros nomes aos servidores de `dns` ou aos do host. Responde por UDP e TCP (uma resposta que não cabe no UDP vem truncada).
- `/etc/hosts` é como o Docker escreve: as linhas do loopback e de multicast, `extra_hosts` e uma linha com o nome do contêiner para cada endereço dele. Os outros contêineres não são listados: os nomes deles vêm do DNS.
- Na `bridge` padrão não há nomes, como no Docker: só `--link` os acrescenta, como linhas de `/etc/hosts`. Numa rede do usuário, `--link` e `links` do Compose acrescentam um alias no DNS.

## Exemplo de Compose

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

Aqui `web` resolve `db` para o endereço dele em `back` e se conecta; o host alcança `web` na porta 8080.

## Comandos de rede do Docker

`network create`, `ls`, `inspect`, `rm`, `connect`, `disconnect` e `prune` funcionam e guardam os dados em `ELFO_HOME\meta\networks`. `create` aceita `--driver`, `--subnet`, `--gateway`, `--ip-range`, `--aux-address`, `--ipv6`, `--ipv4=false`, `--internal`, `--attachable`, `--label` e `-o`; `ipam.config` e `enable_ipv6` do Compose fazem o mesmo. Sub-redes sobrepostas são recusadas.

| Driver | Comportamento |
| --- | --- |
| `bridge` | O padrão |
| `macvlan`, `ipvlan` | Os contêineres têm endereços próprios e não publicam portas. `parent`, `macvlan_mode`, `ipvlan_mode` e `ipvlan_flag` são verificados; os modos `private` e `vepa` isolam os contêineres entre si |
| `host`, `null` | Só as redes predefinidas `host` e `none` |
| `overlay` | O erro do Docker para um nó que não é gerente de swarm |

`network connect` aceita `--ip`, `--ip6`, `--link-local-ip`, `--link`, `--alias` e `--driver-opt`. Das opções de driver (`-o`, `driver_opts` do Compose), `enable_icc=false` impede os contêineres de se alcançarem, `enable_ip_masquerade=false` os impede de sair, `host_binding_ipv4` define onde escutam as portas sem endereço, `com.docker.network.driver.mtu` define o MTU e `com.docker.network.container_iface_prefix` o nome das interfaces. Por endpoint, `com.docker.network.endpoint.ifname` e `com.docker.network.endpoint.sysctls` funcionam. As outras só são registradas.

## Limites

- SCTP (sockets um para um e um para muitos, com limites de mensagem, fluxos e protocolo de carga, compartilhados com processos criados por fork) funciona entre processos e contêineres. `sctp_getpaddrs`, `sctp_getladdrs`, `SCTP_STATUS` e as opções de endereço do par respondem como no Linux, e uma associação entre pontas em várias redes tem um caminho por endereço: heartbeats os vigiam, os dados passam a outro quando um se perde, e `sctp_bindx`, `sctp_connectx` e as notificações de mudança de endereço funcionam.
- Contêineres `macvlan` e `ipvlan` só são alcançados por contêineres deste computador: colocá-los na rede física exigiria um driver de adaptador de rede no Windows.
- Com `network_mode: host`, `netlink` e `/proc/net` mostram os adaptadores do host; os sockets do próprio Windows aparecem sem dono nem filas. `/proc/<pid>/fd` de outro processo lista só os sockets dele. O Windows não diz quantas conexões esperam ser aceitas, então um socket em escuta com alguma mostra 1.
