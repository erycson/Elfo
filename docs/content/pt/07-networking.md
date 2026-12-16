---
title: Rede
section: Conceitos
---

# Rede

O Elfo não cria adaptadores de rede virtuais. Os sockets do convidado são sockets Winsock reais. O loader traduz as portas e roteia o tráfego entre contêineres por meio de endereços de loopback virtuais.

## Portas

O convidado enxerga seus próprios números de porta, e o Elfo os mapeia para portas do host.

- Uma porta publicada `8080:80` mapeia a porta 8080 do host para a porta 80 do convidado. O convidado escuta na 80, e `getsockname`, `accept` e `recvfrom` reportam todos 80.
- Uma porta não publicada recebe uma porta livre escolhida pelo sistema. Ela só é alcançável pelo próprio contêiner, por meio do número de porta do convidado.
- Com `network_mode: host`, o convidado usa diretamente os números de porta do host.

A tabela de porta do convidado para porta real fica na memória compartilhada pelos processos do contêiner. A tabela reversa fica em cada processo.

A sintaxe de portas aceita intervalos, um endereço na frente (`ip:host:guest`, `[::1]:host:guest`, `ip::guest`) e um sufixo de protocolo `tcp`, `udp` ou `sctp`. TCP e UDP são tabelas separadas, e o endereço limita onde a porta do host escuta (`host_ip` na forma longa). `sctp` é publicado como TCP. Na forma longa, `mode`, `name` e `app_protocol` são aceitos e ignorados. `-P` publica as portas `EXPOSE` da imagem e as de `expose` em portas livres do host.

Conectar continua funcionando depois de muitas conexões curtas ao mesmo endereço, como no Linux: o Windows escolhe as portas locais em sequência, não pula uma que ainda está em `TIME_WAIT` e fica sem portas após cerca de 16 mil. Nesse caso o Elfo abre um socket novo, liga-o a uma porta aleatória abaixo da faixa do Windows e conecta de novo.

No loopback, o `connect` responde na hora: uma porta sem ninguém escutando é recusada em cerca de um milissegundo (o Windows reenviaria o SYN por 2 s), e um socket não bloqueante já está gravável quando a chamada retorna.

Uma conexão TCP de um contêiner para o próprio `127.0.0.1` ou `::1` trafega por um socket `AF_UNIX`, que o Windows move várias vezes mais rápido que o loopback TCP. O programa continua vendo TCP: os mesmos endereços, opções, eventos de `poll` e resets. Portas publicadas, outros contêineres e os demais endereços do contêiner usam TCP como de costume.

## Modos de rede

| Modo | Comportamento |
| --- | --- |
| padrão ou `bridge` | Rede normal via Winsock, com a rede do projeto descrita abaixo |
| `host` | As portas do convidado são as portas do host |
| `none` | Fechada: apenas loopback e o endereço não especificado funcionam; qualquer outro falha com `ENETUNREACH` |
| rede `internal` | Mesmo comportamento fechado, apenas com a capacidade `privateNetworkClientServer` |

Um serviço é tratado como `internal` quando todas as suas redes são internas. Um serviço que cita uma rede não declarada é um erro.

## Redes de projeto e endereços virtuais

Os serviços de um projeto Compose (e os contêineres que compartilham uma rede de usuário) se alcançam por meio de endereços no formato `127.77.0.n`.

- Em um projeto Compose, `n` é a posição do serviço no arquivo, começando em 1. Um projeto pode ter no máximo 250 serviços.
- Para contêineres de `run` em redes de usuário, cada contêiner recebe um índice de 1 a 250, salvo como `index` em seu spec. No máximo 250 contêineres podem estar em redes ao mesmo tempo.

Uma conexão para `127.77.0.n:port` é roteada para a porta real do host que o serviço publicou. O mapeamento vive em uma seção compartilhada chamada `Local\elfo-net-<hash of the project>` com 2048 entradas. Se o serviço de destino não estiver escutando, a conexão vai para a porta 1 e é recusada, que é o que o chamador espera.

## Resolução de nomes

Em um contêiner, o Elfo monta os próprios `/etc/hosts`, `/etc/hostname` e `/etc/resolv.conf` por cima do que a imagem trouxer, como o Docker. Sem `hostname`, o nome de host do contêiner é o id curto.

- `/etc/hosts` mapeia estes nomes para `127.77.0.n` para serviços que compartilham uma rede (nunca para `network_mode: none`): o nome do serviço, seus `aliases` e `container_name`. Um serviço pode alcançar a si mesmo pelo nome. As entradas de `extra_hosts` são adicionadas.
- Para contêineres de `run`, `hosts_of` calcula o nome do contêiner, o id de 12 caracteres e os aliases de rede dos pares em execução nas redes compartilhadas. A lista é gravada em `elfo-hosts-<pid>.txt` na pasta de controle do contêiner (linhas `ip<TAB>name`), e a thread de controle atualiza `/etc/hosts` enquanto o contêiner executa.
- `/etc/resolv.conf` usa os servidores DNS do host (no máximo 3), a menos que `dns` ou `dns_search` esteja definido.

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

Aqui, `web` resolve `db` para um endereço `127.77.0.n` e se conecta a ele; o host alcança `web` na porta 8080.

## Comandos de rede do Docker

`network create`, `ls`, `inspect`, `rm`, `connect`, `disconnect` e `prune` existem e armazenam metadados em `ELFO_HOME\meta\networks`. `--subnet` e `--gateway` (`ipam.config` no Compose) são armazenados e mostrados pelo `inspect`. Só existe o driver `bridge` (`local` também é aceito); outros drivers são um erro.

`network connect` aceita `--ip`, `--link-local-ip`, `--link` e `--alias`; como no Docker, `--ip` exige uma rede criada com `--subnet`. Das opções de bridge (`-o`, `driver_opts` do Compose), `enable_icc=false` impede que os contêineres se alcancem, `enable_ip_masquerade=false` impede o acesso ao exterior e `host_binding_ipv4` define onde escutam as portas sem endereço; as demais só são registradas. `--ip6` aparece no `inspect`, mas não é roteado.

## Limites

- `sctp` é tratado como TCP.
- A porta 1 representa "não está escutando".
- Um endereço fixo (`--ip`, `ipv4_address`) em uma rede definida pelo usuário é respeitado; sem ele, os contêineres se alcançam em `127.77.0.n`. Sub-redes não são impostas.
- O `netlink` mostra `lo` e a `eth0` do próprio contêiner, com seu endereço e MAC; com `network_mode: host`, mostra os adaptadores do host.
