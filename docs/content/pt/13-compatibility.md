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
- Limites de memória, CPU, pids, ulimits, memória compartilhada e taxa de E/S são aplicados, e o `update` os altera com o contêiner rodando. O limite de memória é um cgroup do contêiner inteiro, mantido pelo kernel do Windows, com swap (`--memory-swap`), OOM killer e `--oom-kill-disable`. `mem_reservation` e `mem_swappiness` atuam como mínimo de working set e prioridade de memória, e os pesos de E/S de bloco são proporções entre contêineres (veja [Isolamento](isolation.md)).
- Capacidades, grupos, sysctls, `init`, IP e MAC fixos, modos de namespace, dispositivos e `--sig-proxy`: veja [Contêineres](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` e as flags `config --no-*` funcionam como descrito em [Contêineres](containers.md).
- Reservas de GPU (`deploy.resources.reservations.devices`, `gpus`) dão ao contêiner a placa (veja [Placa de vídeo](containers.md#placa-de-vídeo)); `credential_spec` é recusado como no Docker para contêineres Linux. `propagation`, `selinux` e `recursive` de um bind não mudam nada, como em um host sem SELinux nem submontagens.

## Ainda diferente

- Memória mais swap conta as páginas com conteúdo e os dados de todo `read`. Uma página que o programa enche de zeros com as próprias instruções (`memset` em memória nova) é devolvida pelo Windows se ele a paginar antes de o loader olhar, e então não é contada.
- O cache do build é o do BuildKit (registry, local, inline, S3, Azure Blob, GitHub Actions). Os passos sobre uma imagem base que só o Elfo tem (construída e não enviada) ficam em cache só para o Elfo.
- Redes `macvlan` e `ipvlan` não alcançam a rede física: um MAC separado ou um novo endereço na placa exige um driver ou direitos de administrador.
- Programas do Windows não alcançam uma porta SCTP.
- NFS com Kerberos: só os enctypes AES; as credenciais são os arquivos em `ELFO_HOME` (sem `rpc.gssd`, keyring do kernel ou caches em diretório, PKINIT ou FAST, nem referrals: o realm vem de `[domain_realm]` ou `default_realm`); os tickets não são renovados, então o cache de um usuário precisa ser recriado quando expira.
- Um arquivo de um volume NFS ou um dispositivo de som passado a outro contêiner por `SCM_RIGHTS` é atendido pelo contêiner que o enviou: depois que este termina, as operações nele falham com `EIO`. Um descritor de mixer ou de MIDI recebido exige o dispositivo de som no contêiner que o recebe.
- [Hooks de CDI](08-containers.md#hooks-de-cdi): um hook Linux roda dentro do contêiner em vez de no host, um hook Windows trabalha em uma cópia do rootfs e o `poststop` não vê o rootfs.
- Cada processo tem a sua própria cópia de um conjunto epoll, depois de `fork` e quando o recebe por `SCM_RIGHTS`: um `epoll_ctl` posterior em um processo não é visto pelos outros. Uma cópia recebida mantém abertos os arquivos que observa até ser fechada.
- Programas CUDA feitos sobre a `libcudart`, incluindo o PyTorch, precisam de uma imagem glibc e de um host com WSL.
- Vulkan e OpenGL não chegam à placa em um programa executado depois de um `fork` quando o processo pai já a tinha usado (o OpenGL roda na CPU): o driver do Windows não sobrevive à cópia. O mesmo vale para CUDA em imagens sem glibc ou em hosts sem WSL.
