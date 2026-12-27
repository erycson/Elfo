---
title: Como funciona
section: Conceitos
---

# Como funciona

Esta página descreve o que o Elfo faz entre `loader program` e a primeira instrução do convidado, e como ele continua funcionando depois.

## Visão geral

```text
  Linux ELF file
       |
       v
  +-----------+   +-----------+   +----------+   +-------------+
  | mm / files|-->| ELF image |-->| rewrite  |-->| stack, VEH, |--> guest code
  | /proc     |   | (+ interp)|   | syscalls |   | entry       |    (native CPU)
  +-----------+   +-----------+   +----------+   +-------------+
                                                       |
        guest executes `syscall`  ---->  int3 / jmp stub
                                                       |
                                                       v
                                         vectored exception handler
                                                       |
                                                       v
                                      sys::* (syscall table) -> Windows
```

O convidado roda no mesmo processo Windows que o loader. Os ponteiros Linux são ponteiros reais nesse processo, então ler a memória do convidado não exige cópia.

## Sequência de carga

O `loader.rs` executa estes passos, em ordem:

1. Iniciar o gerenciador de memória (`mm`).
2. Iniciar a camada de arquivos e o `/proc`.
3. Mapear a imagem ELF, mais seu interpretador quando o arquivo tem `PT_INTERP`. Interpretadores como o `ld-musl` são lidos a partir da raiz do convidado.
4. Reescrever o código executável.
5. Definir as proteções de página.
6. Instalar o vectored exception handler (VEH).
7. Montar a pilha inicial: `argc`, `argv`, `envp` e o vetor auxiliar.
8. Saltar para o ponto de entrada.

Arquivos `ET_EXEC` são mapeados em seus endereços fixos. Arquivos `ET_DYN` (PIE e o linker dinâmico) são colocados na arena de memória.

## Interceptação de syscalls

Programas Linux x86-64 chamam o kernel com a instrução `syscall` (bytes `0F 05`). O Windows não a entenderia. Antes de o convidado rodar, o `rewrite.rs` desmonta o código executável com o `iced-x86` e substitui cada `syscall`:

- A substituição padrão é `int3` mais um `nop`. O breakpoint gera uma exceção, e o VEH trata a chamada e retoma a execução logo depois dela.
- Caminho mais rápido: quando existe uma janela de pelo menos 5 bytes terminando na `syscall`, ela é substituída por um `jmp rel32` para um pequeno stub que chama o tradutor diretamente (`sys::fast`). Uma janela só é usada se nenhuma instrução nela desvia o fluxo ou usa endereçamento relativo a RIP, e se nenhum alvo de salto cai dentro dela. Caso contrário, o Elfo recorre ao `int3`.

Como no Linux, uma syscall, inclusive o `fork`, não altera nenhum registrador além de `rax`, `rcx` e `r11`. Código do Windows pode alterar parte dos registradores SIMD, e um processo clonado começa sem os demais, por isso o stub guarda `xmm`, `ymm`, `zmm` e `mxcsr` na pilha durante a chamada (`simd.rs`).

Definir `ELFO_NO_TRAMP` (com qualquer valor) desativa os stubs de salto, o que é útil para comparar os dois caminhos.

Somente bytes comprovadamente de instruções são alterados. Seções executáveis também guardam constantes (tabelas, textos) que se leem como código, então a prova parte do que o arquivo declara como código (tabela de unwind, símbolos, pontos de entrada, tabela de funções do Go) e segue dali os saltos, as chamadas e as tabelas de `switch`. Em um arquivo sem tabela de unwind, como um programa estático depois do `strip`, também conta uma função a que só ponteiros nos dados levam, desde que a seção inteira se leia como instruções; os bytes que o linker deixa entre duas seções não fazem parte de nenhuma. Um `syscall` seguido da comparação e do salto para trás que o repetem depois de um sinal conta como tal mesmo onde nada leva até ele. Uma instrução que tem esses dois bytes dentro dela, em uma constante, um deslocamento ou a distância de um salto, vai para um stub que faz o mesmo sem eles (`rewrite/carry.rs`), já que um salto para o meio dela os executaria; custa cerca de 1 ns por vez, e nada em um salto condicional não tomado. Qualquer outro `0F 05`, dentro ou fora das seções declaradas como código, não é tocado: a página dele é mapeada sem permissão de execução e, quando o programa chega lá, o código é seguido a partir do endereço exato em que o processador está. Se isso provar que não resta `syscall` a encontrar na página, ela é aberta; senão, o que roda nela roda a partir de uma cópia, liberada quando a página é desmapeada. Essa página é aberta já na primeira chegada, com os registradores de depuração de todas as threads apontados para os `0F 05` ainda em dúvida, então roda em velocidade plena e só para se um deles estiver prestes a rodar. Os registradores são quatro: quando estão ocupados, uma página a que o programa volta sempre os toma da que os tem há mais tempo. Uma instrução que precisa rodar sozinha na própria página faz isso com as outras threads paradas. Se outra coisa na máquina tomar esses registradores, como faz um depurador, essas páginas são fechadas de novo e assim ficam. O mesmo acontece quando nada ao alcance de um salto está livre para uma cópia. O código é reescrito uma vez e depois tornado somente leitura e execução (W^X). Uma biblioteca da imagem mapeada com permissão de execução é uma visão copy-on-write da própria imagem: só as páginas com `syscall` são corrigidas, o restante é compartilhado por todos os processos que a executam e não ocupa memória até ser executado. As páginas corrigidas também não são copiadas em cada processo: assim que um segundo processo mapeia o mesmo código, elas vão para uma seção que todos os processos do contêiner mapeiam. O demais código executável é uma cópia privada. Regiões que o programa mapeia como leitura-escrita-execução são tratadas página por página.

O que a desmontagem encontra no código mapeado de uma imagem do repositório local fica guardado ao lado dela (`<imagem>.scans3`), então os contêineres seguintes da imagem não desmontam as mesmas bibliotecas de novo (cerca de 0,16 s de uma subida do PostgreSQL, 0,3 s de uma do MySQL). O contêiner só informa em que ponto da imagem precisou olhar: o loader fora do sandbox lê esses bytes da própria imagem e grava o arquivo, então um contêiner não consegue mudar o que outro faz com o próprio código. O arquivo é refeito quando a imagem muda, ou a parte do Elfo que encontra as instruções, e o `rmi` o remove.

!!! note "Limite"
    Duas coisas são supostas: que uma constante não contém a distância exata até uma função do arquivo, e que uma biblioteca sem tabela de unwind cujo código se lê como instruções de ponta a ponta não tem constantes. Uma suposição errada custa uma constante alterada, nunca um `syscall` que o Elfo não vê: cada `0F 05` que pode rodar está corrigido, retirado da sua instrução, em uma página sem permissão de execução ou vigiado por um registrador de depuração. No código que o programa gera (JIT), só é alterado um `syscall` a que ele chega, porque o programa pode ler esse código; o resto é vigiado da mesma forma. Os testes são `tests/jit.rs` e `constants_among_the_code_are_not_patched`, em `tests/musl.rs`.

### Armazenamento local de thread

Programas Linux endereçam dados locais de thread por meio do segmento `fs`. Com as instruções FSGSBASE (processadores x86-64 desde 2012, habilitadas pelo Windows 10 em diante), cada thread do convidado carrega a própria base no registrador FS e os acessos rodam intocados. O Windows zera o registrador ao trocar de thread: o próximo acesso falha, porque nada está mapeado perto do endereço 0, e o VEH repõe a base e repete a instrução. O Windows grava essa falha na pilha em uso, e uma pilha do convidado pode ter poucos KB (goroutines do Go); por isso os acessos que comportam um salto são reescritos de qualquer forma para ler a base no TEB da thread, o que não falha.

A base fica no campo ArbitraryUserPointer do TEB. Sem essas instruções, ou com `ELFO_NO_FSGSBASE` definida, todo acesso precisa usá-lo: `fs:[disp]` e `fs:[reg+disp]` são reescritos da mesma forma. Quando a instrução é menor que os 5 bytes do salto, as instruções simples seguintes vão junto para o stub. O que sobra (um desvio no meio, instruções de pilha) permanece como `int3` e é emulado pelo VEH (`fsemu.rs`, com operações aritméticas inteiras em `alu.rs`).

## Modelo de memória

O `mm.rs` gerencia a memória do convidado como um placeholder NT (a arena) dividido em páginas de 4 KB, em duas camadas:

- Regiões (VMAs): o que o convidado pediu com `mmap`, `mprotect`, `brk` e similares.
- Views: os mapeamentos reais do Windows, criados com `NtCreateSection`, `NtMapViewOfSection` e `NtUnmapViewOfSection` (`section.rs`), com os códigos de status NT convertidos em `errno`.

Mapeamentos privados são copy-on-write. Um arquivo que cresce é resolvido quando o acesso gera falta. Um arquivo que encolhe é resolvido após a syscall. O NTFS não trunca um arquivo enquanto algum processo tiver uma view dele, então o `neighbors.rs` faz os outros processos Elfo soltarem suas views, deixa o truncamento acontecer e recoloca as views.

Arquivos que vivem na RAM usam uma estrutura de blocos descrita em [Armazenamento](storage.md#arquivos-em-ram).

Um contêiner não copia a imagem para a RAM: um arquivo da imagem é lido da imagem mapeada até que algo o altere. Os arquivos grandes (64 KB ou mais) ficam alinhados a páginas no `<image>.flat` descompactado, então um `mmap` privado de um arquivo inalterado é uma view desse arquivo, com as páginas lidas sob demanda.

### Faltas

Um acesso inválido (além do fim de um mapeamento de arquivo, a um intervalo não mapeado ou contrário à proteção da página) vira `SIGBUS` ou `SIGSEGV`, entregue ao handler do convidado, e instruções ilegais e erros de divisão viram `SIGILL` e `SIGFPE`. Sem handler, o processo morre, como no Linux.

## Processos

- `fork`, `vfork` e `clone` usam `RtlCloneUserProcess`, o clone de processo nativo do NT, que fornece semântica de copy-on-write. O filho é um novo processo Windows. Os processos de um mesmo contêiner fazem `fork` ao mesmo tempo.
- `execve` substitui o programa dentro do mesmo processo Windows (`exec.rs`).
- Uma imagem que o programa novo também carrega fica na memória: o mesmo programa, ou o mesmo
  carregador dinâmico. O código dela já está reescrito, então só os dados são renovados a partir do
  arquivo, e 500 `fork` + `exec` de um applet do busybox levam 0,95 s em vez de 1,29 s. Uma imagem
  que o programa antigo desmapeou, sobrepôs ou tornou gravável onde fica o código é carregada de
  novo (`loader.rs`).
- Bibliotecas mapeadas outra vez não são decodificadas outra vez: o código corrigido e seus stubs
  ficam guardados, em forma relativa, na memória que os processos do contêiner compartilham, e são escritos
  sobre o novo mapeamento (`rewrite.rs`).
- O código de saída visto pelo pai é o valor de `exit` do convidado mascarado com `0xff`. A morte por sinal é reportada como 128 mais o número do sinal.
- Uma tabela em uma seção compartilhada (`tree.rs`) registra pai, grupo de processos, sessão, estado de parada e sinais pendentes de toda a árvore de processos.
- Os sinais na fila obedecem a `RLIMIT_SIGPENDING`, cujo padrão é a metade de `kernel.threads-max`, que por sua vez vem da memória da máquina como o Linux o calcula: passado o limite, `sigqueue` e `tgkill` de um sinal de tempo real falham com `EAGAIN` e `kill` entrega sem o que o sinal carrega. Os timers POSIX não contam para ele.
- `sched_setaffinity`, `sched_setscheduler`, `sched_setattr`, `setpriority` e as suas formas `get` alcançam qualquer processo do contêiner, `setpriority` também por grupo de processos e por usuário, com os resultados e erros do Linux (`ESRCH`, `EPERM` pelas credenciais, `EACCES` além de `RLIMIT_NICE`). `sched_rr_get_interval` dá 100 ms com `SCHED_RR`, 0 com `SCHED_FIFO` e a fatia do escalonador justo nos demais.
- `SCHED_DEADLINE` é aceito e informado como no Linux, com as suas recusas: `EINVAL` para runtime, deadline e período que não cabem, `EPERM` sem `CAP_SYS_NICE` (ou para uma thread que não pode rodar em todos os processadores), `EBUSY` além de 95 % dos processadores ou para uma afinidade que deixe algum de fora, e `EAGAIN` para `fork` e novas threads sem `SCHED_FLAG_RESET_ON_FORK`. O Windows não tem escalonador por prazo: essa thread roda na prioridade de thread crítica de tempo (15), como as de `SCHED_FIFO` e `SCHED_RR`. Nenhum tempo de execução é reservado nem imposto, `SCHED_FLAG_DL_OVERRUN` não envia `SIGXCPU`, e os 95 % são contados em cada contêiner por si.
- O estado compartilhado que precisa sobreviver ao `fork` (arquivos em RAM, IPC SysV, locks) fica em memória herdada no mesmo endereço.
- O filho avisa o pai de que terminou assim que não segura mais nada que o pai possa notar (descritores, locks, views de arquivos em disco), sem esperar o Windows desmontar o processo. Um filho que ainda tem outras threads rodando é informado pelo Windows.
- Os arquivos em RAM são mantidos para o contêiner por um processo criado só para isso, que não tem thread e nunca roda. Os demais pegam um handle apenas dos arquivos que têm abertos, então o `fork` e o fim de um processo custam conforme o que está aberto, e não conforme a quantidade de arquivos do contêiner (veja [Armazenamento](storage.md#arquivos-em-ram)).
- Quando o primeiro processo de um contêiner termina, os outros são mortos, como o Linux faz com um namespace de PID. Contêineres que compartilham o namespace de PID não são afetados.

## Threads

Cada thread do convidado é uma thread do Windows. Sua base fs fica no TEB. Um portão faz o `fork` esperar até que as outras threads saiam do loader, de modo que um clone nunca capture uma thread no meio do código do loader.

As filas de espera de futex ficam na memória do loader (`futex.rs`). Entre `fork`s, cada processo tem sua própria fila: quem acorda um futex compartilhado entre processos também toca um evento nomeado, então quem espera em outro processo acorda na hora, e ainda olha a palavra de tempos em tempos, o que o Linux permite como despertar espúrio. Os locks de `fcntl` e `flock` acordam quem espera do mesmo modo.

## Sinais

`signals.rs` e seus submódulos implementam disposições, máscaras, entrega na pilha do convidado, `rt_sigreturn` e timers (`alarm`, `setitimer`, `timer_create`). A entrega monta um frame de sinal na pilha do convidado e desvia a thread para o handler. Sinais enviados a outros processos usam a tabela da árvore de processos.

## Arquivos, pipes e sockets

Operações 1:1 vão direto para o Windows. Pipes usam pipes NT. Sockets usam Winsock; sockets de datagrama `AF_UNIX` são transportados por loopback UDP, e `SOCK_SEQPACKET` é um fluxo com prefixo de comprimento. O tráfego de um stream `AF_UNIX` não pega nenhuma trava compartilhada até que um descritor seja enviado por ele (`SCM_RIGHTS`). `poll`, `select` e `epoll` esperam os sockets pelo AFD poll do NTDLL (`afd.rs`) e acordam assim que há tráfego; o Windows não dá nada em que esperar por dados num pipe, então quem escreve, lê ou fecha um pipe, FIFO, `eventfd` ou fila de mensagens do contêiner toca um evento nomeado no qual os que esperam dormem (`bell.rs`); sem ninguém esperando, tocar custa uma leitura de memória. O que é escrito de fora do contêiner, o console e os arquivos são verificados periodicamente. O AIO nativo do Linux executa cada requisição no momento do envio. Um arquivo aberto com `O_SYNC` ou `O_DSYNC` é gravado direto no disco (write-through). Links simbólicos são links relativos nativos quando possível; caso contrário, um reparse point no estilo WSL. As permissões Unix são mantidas em uma tabela virtual indexada pelo ID de arquivo NTFS, e o `cred.rs` impõe as verificações de usuário e grupo. Um nome novo vale desde o início com seu dono e modo: uma verificação que o recusaria enquanto outro processo ainda o cria é refeita.

Outros objetos simulados: FIFOs, locks de `fcntl` e `flock` (em uma seção nomeada compartilhada), `inotify`, `SCM_RIGHTS`, `eventfd`, `timerfd`, `pidfd`, memória compartilhada, semáforos e filas SysV, uma visão `netlink` dos adaptadores de rede e pseudoterminais (`/dev/ptmx`, `/dev/pts/N`), com a disciplina de linha no loader. O terminal do `-t` é um deles, com o estado na memória compartilhada do contêiner; o outro lado é o console, ou arquivos no `exec -t`.

A posição é do arquivo aberto, como no Linux: descritores compartilhados por `dup`, `fork` ou `SCM_RIGHTS` continuam de onde o outro parou, também em uma pasta e em um arquivo do `/proc`. Um usuário que não seja root, e o root sem `CAP_DAC_OVERRIDE`, precisa de permissão de busca em cada pasta do caminho até um nome (`EACCES`), em toda chamada que cita um arquivo. Cada leitura de um socket `SOCK_SEQPACKET` recebe uma mensagem inteira, também com vários leitores.

## /proc

O `procfs.rs` serve um `/proc` virtual:

- `/proc/self` e `/proc/<pid>`: `auxv`, `cgroup`, `cmdline`, `comm`, `cwd`, `environ`, `exe`, `fd/`, `fdinfo/`, `io`, `limits`, `maps`, `mem`, `mountinfo`, `mounts`, `ns/`, `oom_score`, `personality`, `root`, `smaps`, `smaps_rollup`, `stat`, `statm`, `status`, `task/`
- `/proc/meminfo`, `/proc/cpuinfo`, `/proc/uptime`, `/proc/version`
- O nome de um processo e de cada thread (`prctl(PR_SET_NAME)`, `pthread_setname_np`) está em `comm`, `Name` e `stat`, também para os outros processos. As threads de um processo escrevem o `task/<tid>/comm` umas das outras; o `execve` dá o nome do novo programa
- `personality(2)` é guardada para cada thread e passa aos filhos e aos novos programas; aparece em `/proc/<pid>/personality`. Com `ADDR_NO_RANDOMIZE` (como um depurador a define) o próximo `execve` põe o programa, o heap, os mapeamentos e a pilha nos mesmos endereços em toda execução; sem ela, quem escolhe é o Windows. `PER_LINUX32` e `UNAME26` mudam o que `uname` diz, `STICKY_TIMEOUTS` e `READ_IMPLIES_EXEC` agem como no Linux, e as demais flags só são guardadas
- Em `task/<tid>`, `Pid` e o campo 1 de `stat` são a thread e `Tgid` é o seu processo. `/proc/<tid>` de uma thread que não é a primeira abre, embora `/proc` não a liste
- Um processo iniciado por `exec` tem o pai fora do contêiner: `PPid` e `getppid()` são 0, como no Docker
- `status` tem `FDSize` (o espaço da tabela de descritores), `SigQ` (sinais na fila do usuário / `RLIMIT_SIGPENDING`), `VmPin` (0: nada fixa memória), `VmLck` (o que `mlock`, `mlock2`, `MAP_LOCKED` e `mlockall` seguram, dentro de `RLIMIT_MEMLOCK` e com os erros do Linux; nada é mantido na RAM por causa deles) e `VmPTE` (as tabelas de páginas que o Linux usaria para as páginas mapeadas). `Cpus_allowed` tem um dígito para cada quatro processadores da máquina, com uma vírgula a cada 32 processadores. `/proc/thread-self` leva à pasta da thread que chama
- `/proc/<pid>/root/...` e `/proc/<pid>/cwd/...` levam aos arquivos dentro dessas pastas, também no meio de um caminho e para os outros processos do contêiner
- `mounts`, `limits`, `oom_score` e `oom_score_adj` de um processo, `/proc/sys` e também `/sys/class/net` e `/sys/fs/cgroup`
- `maps`, `smaps`, `fd`, `fdinfo`, `io`, `stat`, `statm`, `status`, `auxv` e `ns` são perguntados ao próprio processo, também quando um sinal o parou ou o contêiner está pausado. `smaps` e `smaps_rollup` são medidos página a página, e `VmRSS` é a soma deles, sem a memória do carregador. Uma página que o Windows tirou do working set é residente mas não `Referenced`, e entra em `Swap` quando só está no arquivo de paginação

Alguns campos de `stat` são reportados como zero.

## Ambiente do convidado

O convidado não enxerga o ambiente do Windows.

Um processo de contêiner recebe o que o Docker entrega: `PATH` (o padrão abaixo) e `HOSTNAME`, por cima deles as variáveis da imagem e do usuário (`-e`, `--env-file`, `environment`), `TERM=xterm` só com terminal (`-t`) e `HOME`, quando não está definido, da entrada em `/etc/passwd` do usuário com que o processo roda (`/` se não houver). O `exec` usa as variáveis do contêiner, com o `HOME` do seu próprio usuário e o `TERM` do seu próprio terminal; um healthcheck não tem terminal. Um `RUN` de build não tem `HOSTNAME`.

Para um programa executado diretamente (`elfo ./prog`), o loader remove todas as variáveis `ELFO_*`, `LOADER_TRACE`, `PROCESSOR_*`, uma lista de variáveis exclusivas do Windows e qualquer valor que seja um caminho do Windows. Em seguida, preenche padrões quando ausentes:

| Variável | Padrão |
| --- | --- |
| `PATH` | `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin` |
| `HOME` | `/root` |
| `USER` | `root` |
| `LOGNAME` | `root` |
| `SHELL` | `/bin/sh` |
| `TERM` | `xterm-256color` |

## Rastreamento

Defina `LOADER_TRACE` para imprimir linhas `[trace]` no stderr a partir das partes internas do loader. Ao terminar, cada processo diz quantas vezes chegou a uma página mapeada sem permissão de execução: muitas chegadas à mesma página deixam um programa lento. `LOADER_TRACE=calls` não imprime o rastreamento: ao terminar, cada processo diz, em linhas `[calls]`, quantas vezes fez cada chamada de sistema e quanto tempo elas levaram, e os pedidos que fez ao loader fora do sandbox.
