---
title: Compatibilidade com o Docker
section: Referência
---

# Compatibilidade com o Docker

O Elfo segue o comportamento do Docker. Esta página lista o que já é igual e o que ainda difere porque o Windows não tem equivalente.

## Se comporta como o Docker

- `run` em primeiro plano grava o log do contêiner.
- `pull` imprime a saída do Docker e guarda o digest do registry (`RepoDigests`).
- Volumes anônimos são volumes reais: aparecem em `volume ls`, sobrevivem ao `rm` e são removidos por `rm -v` ou `--rm`.
- Limites de CPU (`--cpus`, `--cpu-period/--cpu-quota`, `--cpu-shares`, `--cpuset-cpus` e, no Compose, `cpus`, `cpu_percent`, `cpu_shares`, `cpuset`) são aplicados pelo Job Object.

## Também como o Docker

- `-P` publica as portas expostas da imagem, e portas UDP e `host_ip` são respeitados.
- Limites de memória, CPU, pids, ulimits, memória compartilhada e taxa de E/S são aplicados, e o `update` os altera com o contêiner rodando. Swap, OOM e pesos de E/S de bloco são validados e informados, não impostos (veja [Isolamento](isolation.md)).
- Capacidades, grupos, sysctls, `init`, IP e MAC fixos, modos de namespace, dispositivos e `--sig-proxy`: veja [Contêineres](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` e as flags `config --no-*` funcionam como descrito em [Contêineres](containers.md).

## Ainda diferente

- `pid: host` (ou `container:x`) e o compartilhamento de IPC com o host ou com outro contêiner não têm efeito.
- `use_api_socket` não tem efeito: não existe socket da API do Docker.
- `--parallel` nunca inicia serviços ao mesmo tempo; o resultado é o mesmo, só demora mais para subir.
- O limite de memória é por processo, não para o contêiner inteiro.
- Há um único terminal (`pts/0`): programas não conseguem criar pseudoterminais por `/dev/ptmx`.
- Opções de montagem (`volumes.bind.*`, `size`/`mode` de tmpfs), opções de rede (`--subnet`, `ipam`) e `uid`/`gid`/`mode` de secrets e configs não são aplicadas.
- `deploy.restart_policy.delay`/`window` e reservas de dispositivos não são aplicados.
- O build não tem cache e ignora as flags de BuildKit, rede e recursos.
- O `run` ignora `--pull`, `--log-driver`, `--log-opt`, `--cidfile`, `--detach-keys` e `--health-start-interval`.
- `logs --since/--until` não filtram, e `logs -t` mostra o horário da impressão.
- O `update` não altera contêineres criados pelo Compose, e `credential_spec` é rejeitado.
