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

## Ainda diferente (e por quê)

- `cp`, `exec`, `diff`, `commit`, `top`, `attach` exigem contêiner em execução: um contêiner parado não tem camada gravável em disco.
- `exec -i` lê todo o stdin antes de iniciar o comando; `exec -t` é ignorado (não há dispositivo de terminal).
- As redes compartilham uma tabela de portas publicadas; UDP e `host_ip` não são distinguidos.
- `volume update` não faz sentido (`[n/a]`).
- Os limites de memória são por processo. As demais chaves de cgroup (blkio, devices, namespaces, IPs fixos) não têm equivalente no Windows e são aceitas com aviso.
- `--parallel`, `--ansi`, `--compatibility`, `--all-resources` são aceitos; a saída é sempre simples.
- `config --no-interpolate`, `--no-normalize`, `--no-path-resolution`, `--no-consistency`, `--resolve-image-digests` são aceitos com aviso: o modelo é sempre resolvido.
