---
title: Visão geral
section: Primeiros passos
---

# Visão geral

O Elfo é um loader escrito em Rust que executa binários ELF Linux x86-64 sem modificações diretamente no Windows. Não há máquina virtual, kernel Linux nem WSL. O binário é mapeado no próprio processo do loader, suas instruções `syscall` são interceptadas e cada chamada é traduzida para uma operação do Windows.

Sobre o loader, o Elfo executa programas como contêineres leves e imita a CLI do Docker e o Docker Compose. Você pode construir uma imagem a partir de um Dockerfile, executá-la, publicar portas, montar volumes e subir um projeto Compose, tudo em um host Windows comum.

## O que o Elfo é

- Um tradutor de syscalls. O código do convidado roda nativamente na CPU; apenas as chamadas de sistema são emuladas.
- Um simulador do que falta no Windows: `mmap`, `/proc`, `fork`, sinais, permissões Unix, pseudoterminais, IPC SysV, FIFOs, inotify e mais.
- Um runtime de contêineres para uma única máquina Windows. O isolamento usa um AppContainer e um Job Object (veja [Isolamento](isolation.md)).
- Uma ferramenta de linha de comando no formato do Docker: `elfo run`, `elfo build`, `elfo ps`, `elfo compose up` e os demais.

## O que o Elfo não é

- Não é um kernel Linux. Não há namespaces de kernel, cgroups nem dispositivos reais: o Elfo simula o que o programa enxerga deles (capacidades, `/sys/fs/cgroup`, `/dev`). As poucas opções sem equivalente estão em [Compatibilidade](compatibility.md).
- Não é um hipervisor. Ele executa apenas binários Linux x86-64, em um host Windows x86-64.
- Não converte programas. O convidado é o arquivo ELF original.
- Não é um daemon. Os comandos são subcomandos do próprio loader; o `elfo api` serve a API do Docker Engine quando um cliente precisa dela (veja [Contêineres](containers.md#api-do-docker)).

Veja [Compatibilidade](compatibility.md) para a lista detalhada de recursos.

## Quando usar

O Elfo é adequado quando você quer executar programas Linux de espaço de usuário ou imagens de contêiner no Windows com pouca sobrecarga e sem instalar uma VM ou um subsistema Linux. Também é útil como bancada de testes: os arquivos do convidado podem ficar na RAM, e o convidado enxerga um ambiente totalmente simulado.

Não é indicado para programas que precisam de recursos reais do kernel: dispositivos brutos, namespaces de kernel, contabilização de cgroups, módulos de kernel ou rede privilegiada.

## Principais recursos

| Área | O que o Elfo oferece |
| --- | --- |
| Execução | ELF x86-64 estático e dinâmico (musl e glibc), PIE, interpretadores `PT_INTERP`, `execve`, threads, `fork`/`vfork`/`clone` |
| Memória | `mmap` simulado (privado com copy-on-write, compartilhado com write-back), arquivos em RAM |
| Arquivos | Disco real por padrão, sistema de arquivos opcional em RAM, `/proc`, `/dev` e `/etc/hosts` virtuais, permissões Unix |
| Processos | Árvore de processos, sinais, timers, IPC SysV, futexes, pipes, FIFOs, pseudoterminais, `inotify`, `eventfd`, `timerfd` |
| Rede | Sockets Winsock, portas visíveis ao convidado, endereços das sub-redes (IPv4 e IPv6), DNS embutido, redes fechadas |
| Contêineres | Registro, logs, eventos, políticas de reinício, health checks, `exec`, `cp`, `diff`, `commit` |
| Imagens | Build de Dockerfile, build de rootfs, imagens OCI e `docker save`, pull e push |
| Compose | Projetos, redes, volumes, perfis, `depends_on`, `develop.watch` |
| Isolamento | AppContainer, limites do Job Object, acesso aos volumes pelas permissões do Windows |

## Comparação com WSL2 e Docker Desktop

| | Elfo | WSL2 | Docker Desktop |
| --- | --- | --- | --- |
| Kernel Linux | Nenhum (syscalls traduzidas) | Kernel real em uma VM leve | Kernel real em uma VM |
| Sobrecarga de memória | Apenas o processo do loader | Uma VM com memória própria | Uma VM com memória própria |
| Recursos de kernel (namespaces, cgroups, dispositivos) | Não | Sim | Sim |
| Limites de recursos | CPU e número de processos via Job Object; memória, do contêiner inteiro, pelo OOM killer do loader; ulimits, tamanho de `/dev/shm` e taxa de E/S no loader | cgroups | cgroups |
| Isolamento | AppContainer e Job Object | Fronteira da VM | Fronteira da VM |
| Cobertura de syscalls | Parcial: o que o Elfo implementa | Completa | Completa |
| API do Docker Engine | Com `elfo api`, sem daemon | Não por si só | Sim |

A troca, com honestidade: o Elfo inicia rápido e dispensa uma VM, mas implementa apenas parte da superfície de chamadas de sistema do Linux, e seu isolamento é mais fraco que a fronteira de uma máquina virtual. Um programa que use uma syscall que o Elfo não implementa vai falhar.

!!! note "Status"
    O roadmap do projeto está encerrado: todas as etapas planejadas foram concluídas. O histórico está no repositório git. A cobertura dos recursos do Docker é acompanhada em [Compatibilidade](compatibility.md).

## Próximos passos

- [Instale](install.md) o Elfo.
- Siga o [Início rápido](quickstart.md).
- Leia [Como funciona](how-it-works.md) para entender o projeto.
