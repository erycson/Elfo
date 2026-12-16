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
- `run` (com opções) e `create` baixam uma imagem que falta, `logs --since/--until` filtram pelo horário de gravação, e `update` também funciona em contêineres criados pelo Compose.
- Pseudoterminais (`/dev/ptmx`), compartilhamento de `pid` e `ipc` entre contêineres e uma camada gravável que sobrevive ao `stop`.

## Também como o Docker

- `-P` publica as portas expostas da imagem, e portas UDP e `host_ip` são respeitados.
- Limites de memória, CPU, pids, ulimits, memória compartilhada e taxa de E/S são aplicados, e o `update` os altera com o contêiner rodando. O limite de memória vale para o contêiner inteiro, com um OOM killer, e `--memory-swap` define o total de RAM mais swap. `mem_swappiness`, `mem_reservation` e pesos de E/S de bloco são validados e informados, não impostos (veja [Isolamento](isolation.md)).
- Capacidades, grupos, sysctls, `init`, IP e MAC fixos, modos de namespace, dispositivos e `--sig-proxy`: veja [Contêineres](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` e as flags `config --no-*` funcionam como descrito em [Contêineres](containers.md).
- Reservas de GPU (`deploy.resources.reservations.devices`, `gpus`) dão ao contêiner a placa (veja [Placa de vídeo](containers.md#placa-de-vídeo)); `credential_spec` é recusado como no Docker para contêineres Linux. `propagation`, `selinux` e `recursive` de um bind não mudam nada, como em um host sem SELinux nem submontagens.

## Ainda diferente

- A API do Docker (`elfo api`) não tem o serviço do BuildKit: o `docker build` precisa de `DOCKER_BUILDKIT=0`. O `docker rename` de um contêiner em execução é recusado.
- O limite de memória é aplicado pelo loader, e não pelo kernel: ele verifica a cada 1 a 50 ms, mais vezes perto do limite, então o uso pode ultrapassá-lo por um instante.
- Endereços IPv6 de contêineres (`--ip6`, `ipv6_address`) são mostrados, mas não roteados.
- O build não repassa agente SSH, não gera atestados e guarda o cache apenas em pastas, não em um registry.
