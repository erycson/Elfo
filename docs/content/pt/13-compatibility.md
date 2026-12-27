---
title: Compatibilidade com o Docker
section: Referência
---

# Compatibilidade com o Docker

O Elfo segue o comportamento do Docker. Esta página lista o que já é igual e o que ainda difere porque o Windows não tem equivalente.

## Se comporta como o Docker

- `run` em primeiro plano é um cliente do contêiner e grava o log dele. `attach`, `start -ai` e as teclas de desanexar (`ctrl-p,ctrl-q`) funcionam, e o contêiner continua quando o cliente some.
- `--network container:x` e `--pid container:x`, e os status de saída 125, 126 e 127 de um `run` que falha.
- As permissões dos arquivos são verificadas para usuários que não sejam root e para o root sem `CAP_DAC_OVERRIDE`.
- `pull` imprime a saída do Docker e guarda o digest do registry (`RepoDigests`).
- Volumes anônimos são volumes reais: aparecem em `volume ls`, sobrevivem ao `rm` e são removidos por `rm -v` ou `--rm`.
- Limites de CPU (`--cpus`, `--cpu-period/--cpu-quota`, `--cpu-shares`, `--cpuset-cpus` e, no Compose, `cpus`, `cpu_percent`, `cpu_shares`, `cpuset`) são aplicados pelo Job Object.
- `run` (com opções) e `create` baixam uma imagem que falta, `logs --since/--until` filtram pelo horário de gravação, e `update` também funciona em contêineres criados pelo Compose.
- Pseudoterminais (`/dev/ptmx`), compartilhamento de `pid` e `ipc` entre contêineres e uma camada gravável que sobrevive ao `stop`.

## Também como o Docker

- O cache do build é o do BuildKit (registry, local, inline, S3, Azure Blob, GitHub Actions). Uma imagem base que só existe nesta máquina não tem digest de registry, então, como no Docker, os passos sobre ela só são reaproveitados onde essa mesma imagem existe.
- `-P` publica as portas expostas da imagem, e portas UDP e `host_ip` são respeitados.
- Limites de memória, CPU, pids, ulimits, memória compartilhada e taxa de E/S são aplicados, e o `update` os altera com o contêiner rodando. O limite de memória é um cgroup do contêiner inteiro, mantido pelo kernel do Windows, com swap (`--memory-swap`), OOM killer e `--oom-kill-disable`. `mem_reservation` e `mem_swappiness` atuam como mínimo de working set e prioridade de memória, e os pesos de E/S de bloco são proporções entre contêineres (veja [Isolamento](isolation.md)).
- Capacidades, grupos, sysctls, `init`, IP e MAC fixos, modos de namespace, dispositivos e `--sig-proxy`: veja [Contêineres](containers.md).
- `--ansi`, `--compatibility`, `--all-resources`, `--parallel` e as flags `config --no-*` funcionam como descrito em [Contêineres](containers.md).
- Reservas de GPU (`deploy.resources.reservations.devices`, `gpus`) dão ao contêiner a placa (veja [Placa de vídeo](containers.md#placa-de-vídeo)); `credential_spec` é recusado como no Docker para contêineres Linux. `propagation`, `selinux` e `recursive` de um bind não mudam nada, como em um host sem SELinux nem submontagens.

## Ainda diferente

- Redes `macvlan` e `ipvlan` não alcançam a rede física: um MAC separado ou um novo endereço na placa exige um driver ou direitos de administrador. O Docker Desktop para Windows também não suporta `macvlan`.
- Programas do Windows não alcançam uma porta SCTP: o Windows não tem SCTP.
- NFS com Kerberos: as credenciais são os arquivos em `ELFO_HOME` (`krb5.keytab` e `krb5cc_<uid>`); não há `rpc.gssd`, então nenhum keyring do kernel nem coleção em diretório do host é consultado, e das identidades PKINIT, smart cards (`PKCS11:`) não são lidos, pois o contêiner não tem leitora. A armadura FAST não é pedida, assim como o `rpc.gssd` também não pede; um ticket obtido por `kinit -T` é usado a partir do cache.
- Um arquivo de um volume NFS ou um dispositivo de som passado a outro contêiner por `SCM_RIGHTS` é atendido pelo contêiner que o enviou: depois que este termina, as operações nele falham com `EIO`. Um descritor de mixer ou de MIDI recebido exige o dispositivo de som no contêiner que o recebe.
- [Hooks de CDI](08-containers.md#hooks-de-cdi): um hook Linux roda dentro do contêiner em vez de no host, um hook Windows trabalha em uma cópia do rootfs e o `poststop` também vê uma cópia.
- Programas CUDA feitos sobre a `libcudart`, incluindo o PyTorch, precisam de uma imagem glibc e de um host com WSL.
- Vulkan e OpenGL não chegam à placa em um programa executado depois de um `fork` quando o processo pai já a tinha usado (o OpenGL roda na CPU): o driver do Windows não sobrevive à cópia. O mesmo vale para CUDA em imagens sem glibc ou em hosts sem WSL.
- `ptrace` se anexa a threads, para e solta cada uma (`PTRACE_TRACEME`, `ATTACH`, `SEIZE`, `INTERRUPT`, `LISTEN`, `CONT`, `DETACH`, `KILL`) e avisa quem as rastreia dos sinais delas; os registradores (também os estendidos) e a memória de uma thread parada podem ser lidos e escritos, com o código como o programa o tem. Ele para nas duas pontas de cada chamada de sistema e deixa quem rastreia mudá-las (`SYSCALL`, `SYSEMU`, `GET_SYSCALL_INFO`). O passo a passo, os pontos de parada e os registradores de depuração (pontos de parada e de observação do processador) também funcionam. Os eventos de `SETOPTIONS` também, com as novas threads e os filhos rastreados desde o nascimento (`strace -f`). Não há `PTRACE_O_TRACESECCOMP`, `PTRACE_SINGLEBLOCK` nem paradas das outras threads em `exit_group`, e o filho de `vfork` não segura o pai. `process_vm_readv` e `/proc/<pid>` funcionam, com as mesmas permissões do Linux.
