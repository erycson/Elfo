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

- Limites de memória, CPU, pids, ulimits, memória compartilhada, swap, OOM e E/S de bloco são aplicados, e o `update` os altera com o contêiner rodando.
- Capacidades, grupos, sysctls, `init`, IP e MAC fixos, modos de namespace, dispositivos e `--sig-proxy`: veja [Contêineres](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` e as flags `config --no-*` funcionam como descrito em [Contêineres](containers.md).

## Ainda diferente (e por quê)

- `volume update` não faz sentido (`[n/a]`).
- `-P` não publica as portas da imagem automaticamente.
- `pid: host` e o compartilhamento de IPC com o host ou com outro contêiner não têm efeito: processos do Windows não são processos Linux.
- `use_api_socket` não tem efeito: não existe socket da API do Docker.
- `--parallel` nunca inicia serviços ao mesmo tempo; o resultado é o mesmo do Docker, só demora mais para subir.
