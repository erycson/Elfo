# Elfo: degraus do roadmap

Acompanhamento vivo. Os dados ficam aqui (arquivo versionado), e a memória só aponta para este arquivo.
Status: `feito` (commitado), `pronto` (funciona e testado, sem commit), `em andamento`, `pendente`.

| # | Degrau | Status | Commit |
|---|--------|--------|--------|
| 1 | ELF estático, syscall→int3 + VEH, hello world musl | feito | b9f7c88, c8db0b7, 65f0899 |
| 2 | busybox estático do Alpine (echo, sh, ls, cat, printf, uname) | feito | 86ef193 |
| 2b | /proc virtual (exe, cmdline, maps, status, meminfo, cpuinfo, uptime), mmap com arquivo, escrita em arquivo (open/write/pwrite/ftruncate/unlink), dup/dup2/F_DUPFD e mmap MAP_SHARED com write-back (trocado por view nativa no degrau 15) | feito | commit do degrau 2b+3 (ver git log) |
| 3 | Binário dinâmico: PT_INTERP + ld-musl, mmap executável com reescrita de código | feito | mesmo commit do 2b |
| 4 | Python, depois PHP | feito | commit do degrau 4 (ver git log) |
| 5 | AppContainer + Job Object | feito (AppContainer padrão em `run`) | commit do degrau 5 (ver git log) |
| 6 | Trampolines para read/write/futex (quentes) | feito (ganho pequeno, ver nota) | commit do degrau 6 (ver git log) |
| 7 | Imagem OCI (rootfs + Compose + volumes + build em arquivo único) | feito | `loader build` / `loader run`, `src/imagem.rs`, `tests/imagem.rs` |
| 8 | I/O direto no Windows: open sem stat prévio, fstat sem clonar caminho, inode guardado na abertura | feito | b521777 |
| 8b | Parâmetro ELFO_TMPFS: prefixos do convidado em RAM, para comparar com tmpfs do Kiri | feito | commit do 8b (ver git log) |
| 9 | Threads reais: clone(CLONE_THREAD) em thread do Windows, futex nativo, base de fs por thread no TEB | feito (ver nota) | commit do degrau 9 (ver git log) |
| 10 | Sinais: rt_sigaction/rt_sigprocmask/kill entregues pelo loader (VEH e Ctrl events) | feito | commit do degrau 10 (ver git log) |
| 11 | fork, exec, pipe e wait: clone do processo pelo NTDLL, `execve` no mesmo processo | feito | commit do degrau 11 (ver git log) |
| 12 | /proc completo (pid/*, fd/, task/, stat, mountinfo) gerado a partir do estado real | feito | commit do degrau 12 (ver git log) |
| 13 | Sockets e poll: sockets sobre Winsock (AF_INET, AF_INET6, AF_UNIX), poll/select/epoll | feito | commits do degrau 13 (ver git log) |
| 14 | mmap com persistência em arquivo: view nativa da seção do arquivo, escrita grava no arquivo (controle de acesso entre processos vem no degrau 11) | feito (parte) | commit do degrau 15 (ver git log) |
| 15 | mmap MAP_SHARED sobre arquivo em RAM: o mapeamento é a própria seção de paginação (mesma página que read/write), sem arquivo do host | feito (ver nota) | commit do degrau 15 (ver git log) |

## Detalhes

### Degrau 11 (processos)
- `fork`/`vfork`/`clone` sem `CLONE_THREAD`: `RtlCloneUserProcess`, com handles herdados e console reanexado no filho.
- `execve`/`execveat` (inclusive `#!`): troca a imagem dentro do mesmo processo Windows, então o pid não muda.
- Pipes anônimos do NT (`pipe`, `pipe2`, `FD_CLOEXEC`, `O_NONBLOCK`, `SIGPIPE`/`EPIPE`); `wait4` e `waitid`.
- Sinais básicos, adiantados do degrau 10 porque o `sh` depende deles: `rt_sigaction`, `rt_sigprocmask`, `rt_sigsuspend`, `pause`, `kill`/`tgkill` no próprio processo, `SIGKILL` em filho e `SIGCHLD`. Entrega na volta das syscalls.
- Teste: `tests/processos.rs` (programa em C e `sh` do busybox).
- Travas (`fcntl` POSIX e OFD, `F_SETLKW` com `EINTR`/`EDEADLK`, `F_GETLK`, `flock`): tabela numa seção de memória com nome, comum a todos os processos do Elfo. Valem entre pai, filhos e execuções separadas sobre o mesmo arquivo; processo morto não segura nada. Programas do Windows não enxergam essas travas (no Linux elas são consultivas). Teste: `tests/travas.rs`.
- Temp FS compartilhado entre os processos do `fork`: nomes, tamanho, atributos, alvo de link e cursor ficam numa seção reservada herdada pelo clone no mesmo endereço (`src/ram/comum.rs`); cada segmento do conteúdo é uma seção cujo handle é entregue a todos os processos da árvore. Um segmento que outro processo também tem não é trocado nem solto ao encolher ou esburacar: é zerado no lugar (a memória volta quando o arquivo deixa de ser partilhado). Teste: `tests/tmpfork.rs`.
- Encolher um arquivo do disco que outro processo do Elfo tem mapeado (o NTFS recusa): quem corta pede aos outros que soltem as views, corta, e eles as repõem; quem tocar o mapeamento nesse meio tempo espera na falta (`src/vizinhos.rs`). Um processo parado por `SIGSTOP` não responde: depois de 2 s o corte devolve `EBUSY`. Testes: `tests/corte.rs`, `tests/tmpfork.rs`.

### 13: feito (poll, select, epoll e sockets)

- Espera: `poll`, `ppoll`, `select`, `pselect6`, `epoll_*` (com `EPOLLET` e `EPOLLONESHOT`), sobre pipes, sockets, arquivos e console. Relógios e `nanosleep` interrompível por sinal.
- Sockets sobre Winsock, handle sempre não bloqueante (o bloqueio é o laço do loader, que entrega sinais): `AF_INET`, `AF_INET6` e `AF_UNIX` (stream, dgram e seqpacket), `socketpair`, `accept4`, `sendmsg`/`recvmsg`, `sendmmsg`/`recvmmsg`, opções, `FIONREAD`/`FIONBIO`, `SO_PEERCRED`.
- `AF_UNIX`: o `bind` cria um nó `S_IFSOCK` na raiz do convidado (disco ou RAM); o endereço real fica em `%TEMP%\elfo-un`. Nomes abstratos pertencem ao socket até ele fechar, mesmo se o processo morrer.
- Sem `/etc/hosts` e `/etc/resolv.conf` na raiz, o loader os gera com os servidores DNS do host.
- Teste: `tests/rede.rs` com `fixtures/musl/rede.c` (com e sem trampolins, e com temp FS em RAM).
- `SCM_RIGHTS` e `SCM_CREDENTIALS`: pipes, arquivos, diretórios, memfd, eventfd/timerfd, sockets e o resto passam entre processos da mesma árvore (fluxo, datagrama e seqpacket). Os handles são duplicados para o destino na hora do envio e a leitura de fluxo não junta bytes de um envio com descritores aos de outro, como no Linux. Teste: `tests/scm.rs` com `fixtures/musl/scm.c`.
- Interfaces de rede (`src/files/netlink.rs`): `AF_NETLINK`/`NETLINK_ROUTE` (RTM_GETLINK, RTM_GETADDR, RTM_GETROUTE vazio, erro para o resto), `getifaddrs`, `if_nametoindex` e os `SIOCGIF*` (CONF, NAME, INDEX, FLAGS, ADDR, NETMASK, BRDADDR, MTU, HWADDR, METRIC, TXQLEN). O convidado vê `lo` (índice 1) e as placas ativas do host como `eth0`, `eth1`...; nomes e índices do Windows não aparecem. Teste: `tests/rede_if.rs` com `fixtures/musl/rede_if.c`.
- Filho de fork: o connect não bloqueante do Winsock, depois de usado no pai, derruba o primeiro connect do filho (ntdll, dentro do mswsock). O connect de socket bloqueante do convidado e o `socketpair` passam a conectar bloqueando, numa thread.

### 10: feito (sinais)

- Frame como no kernel na pilha do convidado ou na `sigaltstack`: `ucontext`, `siginfo`, estado x87/SSE e, com AVX, a área XSTATE com as metades altas dos YMM. O handler pode mudar os registradores (inclusive `rip`) e o `rt_sigreturn` os repõe.
- Falhas do próprio programa viram `SIGSEGV`, `SIGBUS` (inclusive além do fim de um arquivo mapeado), `SIGFPE`, `SIGILL` e `SIGTRAP`, com o endereço e o código do Linux.
- Entrega assíncrona a uma thread que só calcula: ela é suspensa e anda por passo único até estar em código do convidado.
- `SA_RESTART`/`EINTR` em esperas, `nanosleep`, leitura e escrita em pipe e socket; `sigsuspend`, `sigtimedwait`, `signalfd`, fila de tempo real.
- `alarm`, `setitimer` e `timer_create` numa thread do loader com temporizador de alta resolução.
- Entre processos do fork: tabela em memória compartilhada (pid, ppid, grupo, sessão e pendentes) e um evento por processo. `kill` para processo, grupo ou todos, `sigqueue`, `SIGSTOP`/`SIGCONT` com `waitpid` (`WUNTRACED`, `WCONTINUED`), `SIGCHLD` com `siginfo`, `SIG_IGN` colhendo os filhos. Ctrl+C, Ctrl+Break e o fechamento do console viram `SIGINT`, `SIGQUIT` e `SIGHUP`.
- Teste: `tests/sinais.rs` com `fixtures/musl/sinais.c` (com e sem trampolins).

### 9: feito (threads)

- Cada thread do convidado é uma thread do Windows, com a base de fs no TEB. `clone(CLONE_THREAD)` precisa de todos os registradores: o trampolim cai num int3 próprio só nesse caso.
- `futex` (WAIT, WAKE, REQUEUE, CMP_REQUEUE, WAKE_OP, BITSET, PI sem herança de prioridade e lista robusta) com filas na memória do loader. Futex compartilhado entre processos do fork é consultado a cada 1 ms.
- Sinais por thread (máscara, `tkill`/`tgkill`), `SA_RESTART`/`EINTR`.
- O fork espera as outras threads saírem do loader; no filho resta só a que o chamou. `execve` encerra as demais. `exit` termina só a thread.
- A leitura de pipe não bloqueia no Windows: a espera é do loader, interrompível por sinal.
- `/proc/<pid>/task` lista as threads.
- Python `threading`, `ThreadPoolExecutor`, `subprocess` e `asyncio` com subprocesso funcionam.
- O programa não vê o hospedeiro no `argv[0]` nem no ambiente: variáveis do Windows e caminhos `C:\` não passam; `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL` e `TERM` recebem os valores de um Linux.
- Teste: `tests/threads.rs` com `fixtures/musl/threads.c` (com e sem trampolins) e `tests/python.rs`.

### 1 a 2: feito
- Syscalls por int3 + VEH, fs: emulado para `mov` e ALU (add, sub, and, or, xor, cmp, test).
- Testes: `tests/nolibc.rs`, `tests/musl.rs`, `tests/busybox.rs` (pulam se o binário não existir).
- Binário busybox: `fixtures/alpine/fetch.ps1` (fora do git).

### 2b: feito
- `/proc` virtual em `src/procfs.rs`. `self` e o pid real são equivalentes.
- `mmap` com arquivo (MAP_PRIVATE, lido por `pread`) e MAP_FIXED dentro da arena. PROT_EXEC reescreve o código antes de ficar RX. Memória RWX e `mprotect` com `PROT_EXEC` valem (ver "Código gerado").
- Escrita: open com O_WRONLY/O_RDWR/O_CREAT/O_TRUNC/O_APPEND/O_EXCL vai para o disco do host. Shell do busybox faz `echo > arq` e `>>` via dup2.
- MAP_SHARED de arquivo do disco é view nativa da seção do arquivo (degrau 15): a escrita pelo ponteiro vai ao arquivo; msync e a saída do processo chamam NtFlushVirtualMemory. MAP_PRIVATE não grava no arquivo.
- Limitações: a arena tem 8 GB de endereço e não reutiliza endereços após munmap; MAP_FIXED fora da arena é recusado.

### Código gerado pelo programa (JIT)
- Memória anônima RWX: cada página fica ora gravável, ora executável no Windows. Na primeira execução as `syscall` e os acessos `fs:` são reescritos; na escrita os bytes originais voltam. Escrita na própria página que executa anda um passo com tudo liberado.
- `mprotect` para RX reescreve de modo reversível; voltar a RW repõe os bytes do programa.
- O JIT do PCRE (PHP) funciona. Teste: `tests/jit.rs`.

### Descritores sem arquivo e syscalls miúdas
- `eventfd`, `timerfd`, `memfd_create` (com selos), `pidfd_open`/`pidfd_send_signal`/`waitid(P_PIDFD)`, `splice`, `statx`, `openat2` sem restrições, `close_range`, `process_vm_readv`/`writev`, `mlock`. Estado compartilhado entre pai e filho do `fork`. Limite de descritores 1024.
- Teste: `tests/miudas.rs`.

### 3: feito
- ET_DYN (PIE e ld.so) carregado na arena. PT_INTERP resolvido na raiz do convidado (`/lib/ld-musl-x86_64.so.1` vira `<pasta>/lib/ld-musl-x86_64.so.1`).
- AT_BASE e AT_PHDR apontam para o interpretador e para o programa principal.
- Fixture: `fixtures/alpine-dyn/fetch.ps1` baixa busybox 1.37.0-r15 e musl 1.2.5-r12 do Alpine v3.21 (fora do git).
- Testes: `tests/busybox_dyn.rs` (5 casos: echo, sh -c, uname, ls, /proc/self/maps).


### 4: feito (Python e PHP)
- `ELFO_ROOT` escolhe a raiz do convidado (ex.: `fixtures/alpine-py`); sem ela, a pasta do programa. Com ela, argv[0] vira o caminho de convidado (`/usr/bin/python3.12`).
- Fixture: `fixtures/alpine-py/fetch.py` baixa python3 3.12.16-r0 e as bibliotecas (musl dinamico, libs do sistema, ncurses e readline) do Alpine v3.21 (fora do git).
- Syscalls novas: getrandom (BCryptGenRandom), gettid, readv, mremap (move mapeamento compartilhado com o mesmo arquivo).
- st_dev/st_ino agora tem identidade estavel (hash do caminho no host). Sem isso o musl achava que toda biblioteca era a primeira e nao carregava os modulos nativos (`.so`).
- Testes: `tests/python.rs` (aritmetica, stdlib com modulos nativos zlib/sqlite/hashlib/decimal, escrita de arquivo no host). Pulam se o fetch nao foi rodado.
- PHP 8.3 (`fixtures/alpine-php/fetch.py`): resolve sozinho o fecho de dependências de `php83` lendo os APKINDEX de main e community.
- Testes: `tests/php.rs` (aritmética, json/preg/hash/sprintf, escrita no host).
- Limitações do PHP no convidado (testes passam `-d` para contornar):
  - `zend.max_allowed_stack_size=-1`: com o padrão (detecção automática) o PHP lança "Maximum call stack size" logo no início. O PHP calcula a pilha por `/proc/self/maps` quando acha que está na thread principal, e neste caminho nenhuma leitura de maps chega a ocorrer. Causa exata ainda não identificada (o `gettid` do convidado já devolve o pid, como no Linux).

### 5: feito
- `src/sandbox.rs`, ativado por `ELFO_SANDBOX`. O loader se relança como filho suspenso e o põe num Job Object antes de rodar: limite de memória de 2 GB, um processo só, e `KILL_ON_JOB_CLOSE`.
- **AppContainer é o padrão de `loader run <imagem>`** (`ELFO_SANDBOX=0` desliga o isolamento, `=1` só o Job). O perfil `elfo.guest` não tem capacidades. O filho é o loader inteiro (runtime e convidado no mesmo processo), lançado de uma cópia do exe na pasta do próprio perfil (`GetAppContainerFolderPath`), que o AppContainer já acessa: nenhuma ACL é alterada. A imagem entra por seção só de leitura sobre o arquivo e o Compose por seção anônima (`ELFO_PACOTE`), sem o filho abrir nada por caminho. Os volumes passam pelo broker (`src/hostfs.rs`, o processo pai fora do AppContainer): valida o caminho (absoluto, sem `..`, dentro das raízes dos volumes e do cache), abre e duplica o handle ao filho; depois disso `read`/`write` vão direto. Operações por caminho (criar, renomear, apagar, link, `stat`) viram RPC por pipes anônimos, um canal por processo (no `fork` o broker abre um canal novo antes do clone) e só entrega handle a processo do Job. As tabelas de permissões e inodes ficam na memória do convidado. `TEMP`/`TMP` do filho apontam para uma pasta por execução dentro do perfil.
- **PID do contêiner:** o primeiro processo é o 1 (pai 0) e os filhos e threads recebem 2, 3… de um contador na tabela de processos (`src/arvore.rs`, volta em 4194304 como o `pid_max`). O Windows nunca aparece: `getpid`, `getppid`, `gettid`, o retorno de `fork`/`clone` e do `wait4`/`waitid`, `si_pid` dos sinais, `getpgid`/`getsid`, `/proc/self` (`stat`, `status`, `task`), `F_GETLK`, `SO_PEERCRED`, `pidfd`, `sysv` e `mq_notify` usam o número virtual, e `kill`, `tkill`, `setpgid`, `waitpid`, `pidfd_open` e `process_vm_readv` o traduzem de volta. Por dentro tudo continua com o pid real (a tabela guarda o par real e virtual num histórico de 4096 entradas, que sobrevive à morte do filho). Pgid e sid ficam guardados já virtuais. Um processo de outra execução do loader (outro contêiner) aparece como pid 0, como o Linux faz com outro namespace. Custo medido: 300 `fork`+`exec` levam 4,7 s antes e depois (≈15 ms cada), sem diferença fora do ruído; `getpid` é uma leitura atômica. Teste: `tests/pid.rs`.
- Testes: `tests/sandbox.rs` (Job roda e devolve saída; propaga código de saída; `run` de imagem no AppContainer e com `ELFO_SANDBOX=0`); `tests/imagem.rs` roda tudo dentro do AppContainer.

### 6: feito (ganho pequeno, ver nota)
- Janela de instruções lineares (>= 5 bytes) terminando no `syscall` vira `jmp rel32` para um stub RX perto do código. O stub executa a cópia da janela (que deixa o número em rax), salva os registradores do Linux, chama `sys::fast` no ABI Win64 e volta. Vale para qualquer syscall, não só read/write/futex.
- Recusa (int3 como antes): janela com desvio direto, RIP-relativo, ou alvo de salto dentro dela; `syscall` com janela pequena demais.
- `fs:` continua por int3. `ELFO_NO_TRAMP=1` desliga os trampolins (comparação).
- Testes: unitários em `src/rewrite.rs` (janela, alvo de salto, RIP-relativo, stub) e suíte completa passando com e sem trampolins.
- Nota de ganho: 493 trampolins instalados no busybox. Medido com 300 execuções de `busybox echo`: 17,5 s com trampolim contra 18,1 s sem (cerca de 3%). O tempo é dominado pela inicialização do processo, então o ganho não é conclusivo; falta um benchmark com carga de syscalls.
- Limitações: salto indireto (jmp/call por registrador ou memória) não é verificado; o stub não preserva xmm (Win64 trata xmm0-5 como voláteis e o musl não as usa entre syscalls, assumido); a `mov eax` + `syscall` padrão de `read`/`write` no musl não é adjacente, por isso a janela recua até cobrir 5 bytes.

### 8: feito (I/O direto no Windows)

Mede-se o ciclo `fopen`/`fwrite`/`fclose` (2000 vezes) e `file_put_contents` (2000 vezes). Mudanças em `src/files.rs` e `src/sys/fs.rs`:

- `open` abre direto no Windows. A checagem de diretório (`is_dir`) só roda se a abertura falhar, então um arquivo comum não paga um stat extra.
- O inode (`st_ino`) é calculado uma vez na abertura e guardado em `Fd::File`. Antes, cada `fstat` clonava o caminho, fazia lowercase e rodava o hash FNV.
- `fstat_info` lê metadados pelo handle (`GetFileInformationByHandle`), sem clonar caminho.
- Removido `size_of`, que ficou sem uso.

Resultado (PHP 8.3 no Elfo; PHP 8.4 nativo do Windows só como referência):

| Carga | Antes | Depois | Referência |
|---|---|---|---|
| Ciclo fopen/fwrite/fclose ×2000 | ~215 ms | ~149 ms (mediana de 5) | nativo Windows ~165–177 ms |
| file_put_contents ×2000 | 208 ms | 155 ms | Kiri 3 ms (tmpfs em RAM, não é disco) |

O custo que sobra é quase todo do NTFS: `open`+`close` nativo custa ~55 µs por par (111 ms em 2000), e o Elfo fica perto desse piso. Rodadas isoladas de 430 a 1000 ms aparecem também no PHP nativo, então são ruído do sistema de arquivos.

Para cair abaixo desse piso seria preciso manter o handle aberto entre `fopen` e `fclose` (cache de handles). Isso muda a semântica (o arquivo fica travado para renomear e apagar, a não ser que se use FILE_SHARE_DELETE) e precisa de decisão sua antes de implementar. Outra alavanca é excluir a pasta da imagem do antivírus (Microsoft Defender), que cobra no close. Isso é uma configuração de segurança: quem aplica é você.

### 8b: feito (parâmetro ELFO_TMPFS, arquivos em RAM)

Para comparar arquivo com arquivo (o Kiri usa `--tmpfs /rootfs/tmp`), o loader aceita `ELFO_TMPFS=/tmp` (lista separada por vírgula). Caminhos dentro desses prefixos viram arquivos em RAM: começam vazios, somem ao sair, e nada é gravado no disco. Sem a variável, tudo segue no disco. No modo imagem (degrau 7) o rootfs inteiro fica em RAM e a persistência é por volume.

Limites desta versão:

- Arquivo em RAM (temp FS): leitura, escrita compartilhada e privada funcionam; a view é da própria seção de paginação (degrau 15).
- Os prefixos em RAM ocultam o conteúdo do disco na mesma pasta do convidado.
- `open`/`read`/`write`/`lseek`/`dup`/`fstat`/`unlink` estão implementados em RAM. Diretórios em RAM são listados a partir dos arquivos abaixo deles.

### 15: feito (mmap sobre arquivo por seção nativa)

O que foi feito, com as chamadas NT diretas (`NtCreateSection`, `NtMapViewOfSection`, `NtUnmapViewOfSection`, `NtFlushVirtualMemory`), sem a camada Win32:

- Arquivo em RAM (`ELFO_TMPFS`) é um índice (vetor) de segmentos, cada um uma seção de paginação do NT só reservada (`SEC_RESERVE`), com commit conforme o arquivo cresce (`src/ram.rs`). Crescer nunca copia nem troca seção. `read`/`write` e `mmap(MAP_SHARED)` usam as mesmas páginas. Ver `docs/ram-blocos.md`.
- `mmap(MAP_SHARED)` de arquivo do disco é view da seção do próprio arquivo (`NtCreateSection` com o handle). A escrita pelo ponteiro vai ao arquivo; `msync` chama `NtFlushVirtualMemory`. Não há cópia nem writeback simulado.
- A arena é um placeholder do NT fatiado em páginas de 4 KB: view de arquivo e memória privada ficam lado a lado, com endereço e deslocamento múltiplos de 4 KB, como no Linux (`src/mm.rs`).
- Tamanho do segmento (passo de crescimento): `ELFO_CRESCE` = `kb:N`, `mb:N` ou `gb:N`, padrão `mb:2`. `mmap` compartilhado monta uma faixa contínua com os segmentos (placeholders do NT), inclusive além do fim do arquivo, e o ponteiro continua valendo enquanto o arquivo cresce.
- A memória volta quando o Linux a devolveria: `unlink` + último `close`/`munmap`; `ftruncate` que encolhe (mesmo com `mmap` aberto: o segmento cortado é solto, o acesso além do fim falha, e outro entra no mesmo endereço se o arquivo crescer); `fallocate(PUNCH_HOLE)`; `madvise(DONTNEED/FREE/REMOVE)`.
- `munmap` de parte de um mapeamento devolve o trecho página por página (disco, RAM e anônimo).
- Status NT é traduzido para errno do Linux em `section::errno_of` (ENOMEM, EINVAL, EACCES, EBADF; o resto vira EIO).
- Medido: `file_put_contents` ×2000 com arquivo em RAM = 1 ms; no disco (NTFS) = 149 ms; Kiri tmpfs = 3 ms. CPU, chamadas e syscalls não mudaram.

Como o comportamento do Linux é reproduzido:

- `MAP_SHARED` e `MAP_PRIVATE` de arquivo são views em qualquer página; o privado é cópia-na-escrita (`PAGE_WRITECOPY`). `PROT_EXEC` e arquivo gerado (`/proc`) são cópia privada, porque o código é reescrito antes de rodar.
- Páginas além do fim do arquivo ficam sem view (o acesso falha, como o `SIGBUS`). Quando o arquivo cresce, a view é montada na falha de acesso (VEH) ou antes de o buffer ir para o kernel, inclusive se quem cresceu o arquivo foi outro processo do Windows. Quando o convidado o encolhe, as views são ajustadas depois da syscall.
- O Windows recusa cortar um arquivo mapeado: o loader solta as views, repete a operação e as repõe, preservando as páginas privadas já copiadas.
- `mremap` respeita `MREMAP_MAYMOVE` e `MREMAP_FIXED`; sem `MAYMOVE` e sem espaço devolve `ENOMEM` (é como o musl mede a pilha).

A anotação anterior de que o NT só aceitava views em múltiplos de 64 KB valia para `NtMapViewOfSection` comum; sobre placeholder (`MEM_REPLACE_PLACEHOLDER`) a granulação é de 4 KB (`section::tests::placeholder_aceita_view_e_memoria_privada_em_4k`).

Controle entre processos (degrau 11): a seção recebe nome, e o loader controla o acesso dentro da memória dele.

### 12: feito (/proc gerado a partir do estado real)

Nada de /proc vai para disco: cada consulta gera o conteúdo (`src/procfs.rs`), e os descritores vêm da tabela de `src/files.rs`.

- `/proc/self` e `/proc/<pid>` (pid real, `GetCurrentProcessId`): `cmdline` (argv), `comm` (15 bytes, como no Linux), `environ` (envp real), `exe` (link e conteúdo do executável no host), `cwd` e `root` (link para `/`), `maps` (mapa de memória do degrau 15), `fd/` (um link por descritor aberto), `task/<pid>`, `status`, `stat` e `mountinfo`.
- `/proc/meminfo`, `/proc/cpuinfo` e `/proc/uptime`: a partir de `GlobalMemoryStatusEx`, do número de processadores e de `GetTickCount64`.
- `/proc/self/fd/N` abre uma cópia do descritor N, compartilhando o mesmo objeto, como no Linux.
- `PPid` e a coluna 4 de `stat` são o pai real (`InheritedFromUniqueProcessId`, por `NtQueryInformationProcess`). Se o pai já terminou, vale 1, como um órfão reparentado para o init. `getppid` usa o mesmo valor. Conferido: `PPid` igual ao PID do PowerShell que chamou o loader.
- `VmSize`, `VmRSS` e as colunas 23 e 24 de `stat` vêm de `VM_COUNTERS_EX`. Tempos de usuário, de sistema e início (colunas 14, 15 e 22) vêm de `KERNEL_USER_TIMES`, em USER_HZ = 100.
- `task/<pid>` é a única thread. Threads reais chegam no degrau 9.

Campos sem modelo, documentados e fixos: colunas de `stat` como pgrp, session, tty, falhas de página, tempos de filhos, sinais e prioridade real ficam em 0 (prioridade 20 e nice 0). Uid e Gid são 0, como o `getuid` atual.

Limitações conhecidas deste degrau:

- `ls -l /proc/self/fd` lista as entradas como arquivos regulares (o tipo de link não sai no getdents). `readlink` funciona.
- `exe` aponta para `/<nome>`, o nome do programa no convidado, não o caminho completo.
- `VmSize` é a memória virtual do processo no Windows, não o mapa de endereços do Linux.
- `/proc/self/fd` não lista o descritor do próprio diretório que está sendo lido.
- `mountinfo` mostra a raiz como caminho do host e cada prefixo de `ELFO_TMPFS` como `tmpfs`; ids e opções são fixos.

### Syscalls de arquivo e sistema (varredura de programas reais)
Busybox, Python 3.12 e PHP 8.3 rodados no loader; o que apareceu como `ENOSYS` fora de threads, sinais, fork, pipe/poll e sockets foi implementado.
- Arquivos: diretórios, rename, links duros e simbólicos, permissões, dono, tempos, `truncate`, `fsync`, `flock`, `statfs`, `sendfile`, `copy_file_range`, atributos estendidos (lista vazia), `/dev/null`, `zero`, `full`, `random`, `urandom`, `/proc/mounts`.
- No disco, modo, dono e links são gravados no formato do WSL (EAs `$LXMOD`/`$LXUID`/`$LXGID` e reparse `LX_SYMLINK`).
- Sistema: `sysinfo`, `getrusage`, `nanosleep`, prioridade, afinidade, ids (do `user`, ver `cred.rs`), grupos de sessão, `wait4` (`ECHILD`, não há filhos).
- Testes: `tests/arquivos.rs` (disco e RAM) com `fixtures/musl/arquivos.c`.
- Limitações: `flock` em conflito bloqueante sobre arquivo em RAM encerra o loader; travas `fcntl` não valem entre processos do loader; `mknod` cria arquivo comum, FIFO e nó de socket (dispositivo dá `EPERM`); `alarm`/`setitimer` dependem de sinais (degrau 10).

### Requisitos de fork e sockets (valem para os degraus 11 e 13)

- O descritor do Linux é uma referência a uma descrição de arquivo, com cursor e flags compartilhados. Fork duplica a tabela de descritores e compartilha as descrições. Isso já vale para arquivo em RAM, onde o cursor é um `Arc` compartilhado.
- Socket segue o mesmo modelo. A tabela de descrições fica na memória do loader, com contagem de referências. Fork duplica a referência; o handle do Windows vai para o processo filho por duplicação (`NtDuplicateObject`) ou `WSADuplicateSocket`. Fechar de um lado não derruba a conexão do outro enquanto houver referência.
- Implementado: o filho do `fork` herda a tabela e os handles; o socket clonado aceita conexões no filho (`tests/rede.rs`).

### 7: feito (imagem em arquivo único)

```
loader build <rootfs> <compose.yml> -o app.tar
loader run app.tar [-f compose.yml] [args...]
loader run -f compose.yml [args...]      # a imagem vem de `image:` (relativa ao Compose)
```

- **Imagem = OCI/distroless** (`src/imagem.rs`, `src/tar.rs`, `src/json.rs`, `src/sha256.rs`): um tar com `oci-layout`, `index.json`, `blobs/sha256/*` (config, manifesto, uma camada sem compressão) e o `manifest.json` do `docker save`. SHA-256 pelo BCrypt do Windows; o digest de cada blob é conferido na leitura. `run` lê também imagens do `docker save` e OCI de várias camadas (whiteouts `.wh.*` e `.wh..wh..opq`, hardlinks, nomes longos pax/GNU, índice multi-arquitetura linux/amd64). Camadas gzip e zstd são lidas (`flate2`, `ruzstd`). `loader load <tar> [-t nome]`, `loader pull <nome>` (registry v2 por WinHTTP, token Bearer, índice multi-arquitetura, sha256 conferido), `loader images` e `loader build [-t nome] [-f Dockerfile] [-o saida.tar] [--build-arg K=V] [--target estagio] <contexto>` (`src/loja.rs`, `src/registro.rs`, `src/dockerfile.rs`; loja local em `ELFO_HOME`, padrão `%USERPROFILE%\.elfo`). Dockerfile: FROM (scratch, estágio, imagem com pull), ARG, ENV, WORKDIR, USER, CMD, ENTRYPOINT, SHELL, RUN (roda no loader sem AppContainer, como root), COPY/ADD (`--from`, `--chown`, glob, `.dockerignore`, ADD de tar local), multi-stage e `--target`; EXPOSE, LABEL, VOLUME, STOPSIGNAL, HEALTHCHECK, MAINTAINER e ONBUILD são aceitos sem efeito; ADD de URL é erro. Testes: `tests/lojas.rs`. A compatibilidade do arquivo gerado com `docker load` não foi testada.
- **O que a imagem leva:** rootfs mais `Entrypoint`, `Cmd`, `Env`, `WorkingDir`, `User` (do Compose do `build`). Volumes, limites e portas vêm do Compose de execução, como no Docker. Mescla: o Compose vence; trocar `entrypoint` descarta o `Cmd` da imagem; `environment` por chave.
- **Camada:** ao executar, o rootfs inteiro vira arquivos em RAM (a raiz `/` é um prefixo de temp FS). O convidado escreve nele à vontade e nada vai para o disco nem para o arquivo da imagem; tudo some na saída, como a camada gravável de um container. O programa e o interpretador (`PT_INTERP`) são lidos dessa camada, não do host. O ambiente é só o do manifesto (mais o básico de um login root); nada do Windows vaza.
- **Volumes (no Compose de execução):** `origem:destino[:ro]`; caminho relativo vale a partir da pasta do Compose. A tabela de arquivos consulta os volumes antes de qualquer outro caminho; o volume tem precedência sobre a camada e a escrita vai para o host de verdade. Em `ro`, abrir para escrita, criar, remover, renomear, `mkdir`, `chmod` etc. dão `EROFS`. O ponto de montagem aparece na listagem do pai.
- **Manifesto = arquivo do Docker Compose** (`src/yaml.rs` lê o YAML pela crate `saphyr` (YAML 1.2 completo: âncoras, `<<`, `|` e `>`; só um documento); `src/compose.rs` mapeia um serviço). Chaves do Compose, em inglês: `image`, `entrypoint`, `command` (texto ou lista; os argumentos de `run` o substituem), `working_dir`, `environment` (mapa ou lista), `user`, `volumes` (curta `origem:destino[:ro]`, com unidade do Windows, e longa `type/source/target/read_only`), `tmpfs`, `mem_limit`, `pids_limit`, `ports`. Chave não tratada dá erro, nunca é ignorada. Um serviço por arquivo; volume nomeado (`dados:/d`, chave de topo `volumes`) vira uma pasta em `ELFO_HOME/volumes/<nome>`; `networks`, `network_mode` e `ports` valem como descrito abaixo.
- **`user` e permissões (`src/cred.rs`):** `user` (número, nome, `nome:grupo`) é resolvido pelo `/etc/passwd` e `/etc/group` da imagem; getuid/geteuid/getresuid/getgid/getgroups/setuid e variantes seguem as regras do Linux (root troca de usuário e não volta). Arquivo e pasta novos nascem com o dono; `open`, `mkdir`, `unlink`, `rename`, `link`, `chmod`, `chown`, `access` e `execve` conferem rwx por dono, grupo e outros, e o bit sticky. Root passa por um teste de inteiro, sem custo. `/proc/*/status` e `SO_PEERCRED` mostram os ids. Teste: `tests/lojas.rs::user_do_dockerfile_sofre_a_barreira_de_permissao`.
- **Rede (`src/portas.rs`):** o convidado enxerga as portas dele. `ports: "8080:80"` faz o bind da 80 virar a 8080 do host; porta não publicada vira uma porta livre escolhida pelo sistema, e só o contêiner a alcança pela 80, então dois contêineres escutam na 80 ao mesmo tempo. A tabela fica em arquivos da pasta temporária do contêiner (connect entre processos) e em memória (volta, para getsockname/accept/recvfrom). `network_mode: none` tira todas as capacidades de rede do AppContainer (só o loopback interno funciona); `networks` com todas as redes `internal: true` deixa só `privateNetworkClientServer` (sem internet; a rede local continua alcançável, pois o AppContainer não separa mais fino); `network_mode: host` usa as portas do host. Intervalos de portas e `network_mode: service:x` são recusados. Testes: `tests/portas.rs`.
- **Extensão Elfo (não existe no Compose): `cache` no volume** (`direct`, um tamanho como `256MB`, ou `{size, storage: file|ram, path}`). `src/files/cache.rs`. A escrita no volume é registrada num log pré-alocado (padrão `<volume>/.elfo/cache.bin`, escondido da listagem; `path` troca o lugar; `storage: ram` não usa arquivo) e guardada na RAM; o destino recebe os dados depois, em trechos contíguos coalescidos, por ociosidade (200 ms), idade (1 s), volume pendente (`size`), `fsync` e saída. O log é o diário: se a execução morre sem drenar (SIGKILL, falha), a próxima montagem do volume reaplica os registros válidos, avisa `[loader] cache: N registros recuperados` e recomeça com época nova (registro de uma volta ou execução antiga nunca é reaplicado). Anel cheio: o convidado espera a drenagem. Erro de gravação adiada volta no próximo `write`/`fsync`/operação do arquivo. Segundo loader no mesmo cache falha na partida (arquivo aberto sem compartilhamento). Coerência: toda operação por caminho, leitura, `pread`, `fstat`, `lseek(SEEK_END)`, `ftruncate`, `fallocate` e `fsync` drenam antes; mapeamento de arquivo (mmap) passa o arquivo para gravação direta. `fork`, link duro e descritor enviado por `SCM_RIGHTS` drenam tudo e desligam o cache do processo, com aviso. **Limites:** a proteção é contra a morte do processo, não contra queda de energia (o log fica no cache do sistema, salvo com `fsync`); um programa do Windows olhando a pasta vê o arquivo com até ~1 s de atraso. **Medição (honesta):** o cache de escrita sozinho não acelera: 5000 escritas de 100 B levam 14 ms direto, 20 ms com log em arquivo e 12 ms com `storage: ram`; 3000 escritas de 16 KB levam 19 ms direto, 75 ms em arquivo e 23 ms em RAM (sem contar a drenagem, que ainda paga o NTFS). O NTFS já faz write-back; o que o cache dá é o diário, o lote contíguo e o controle do momento da gravação. Testes: unitários em `cache.rs` (coalescência, anel, recuperação, exclusividade) e `tests/cache.rs` (lote, coerência com stat/rename/truncate/fsync, morte e recuperação, log escondido, `storage: ram`, segundo loader).
- **Camada de nomes sobreposta (`src/files/sobre.rs`):** em volume com cache, o arquivo novo (`open` com `O_CREAT`, nome livre no disco, pai sendo pasta real do volume, sem link no caminho) nasce só na RAM, como nó do temp FS. Abrir, ler, gravar, `stat`, `unlink` e `rename` (para nome livre no disco ou da própria camada) valem sobre o nó: o temporário apagado antes de 1 s nunca toca o NTFS. Vai para o disco (cria o arquivo com dados, modo, dono e tempos do nó, e troca os `Fd::Ram` abertos por `Fd::File` com posição e duplicatas preservadas) quando: passa 1 s de idade (thread do cache, ou a próxima volta à tabela), o arquivo chega ao tamanho do cache, `fsync`, `mmap`, `fork`, descritor enviado por `SCM_RIGHTS`, saída, ou qualquer operação por caminho que o toque (`resolve` grava o próprio caminho; listar, `rmdir` e `rename` de pasta gravam o que há dentro). `stat` da camada mostra o mesmo `st_dev` do disco. Medição (3000 × criar, gravar 1 KB, fechar, apagar): 870 ms direto, 317 ms com a camada (2,7×). **Limites, sem maquiagem:** (1) SIGKILL ou queda do loader perde o arquivo novo que ainda estava só na RAM (o log do cache não o cobre; arquivo que já existia continua recuperável); (2) o `st_ino` muda quando o arquivo vai para o disco; (3) travas `flock`/`fcntl` tomadas antes da gravação ficam na identidade antiga, e quem abrir por caminho depois não as vê; (4) um programa do Windows só vê o arquivo novo depois de ~1 s (ou da próxima operação de arquivo do convidado); (5) se aparecer no disco, vindo de fora, um arquivo de mesmo nome antes da gravação, vale o do convidado, com aviso; (6) o limite é de 4096 arquivos novos ao mesmo tempo (acima disso o arquivo nasce direto no disco). Testes: `tests/sobre.rs` (16: temporário que some sem aparecer no disco, observado de fora; idade com o processo vivo; `fsync`; posição e duplicatas depois da gravação; rename; O_EXCL, O_TRUNC, O_APPEND e unlink com descritor aberto; pasta com arquivo novo; mmap; fork; SCM_RIGHTS; operações por caminho; volume sem cache).
- **Correção achada pela camada:** a gravação em lote do cache usava cópia do handle e dividia a posição com o descritor do convidado; um `read` depois de `write` + `lseek` via EOF. Agora o cache grava por um objeto de arquivo próprio (`ReOpenFile`), e há teste (`gravacao_em_lote_nao_mexe_na_posicao_do_descritor`).
- **Links simbólicos no disco (volume e `ELFO_ROOT`):** o link vira link simbólico nativo do Windows (`IO_REPARSE_TAG_SYMLINK`, `CreateSymbolicLinkW` com `ALLOW_UNPRIVILEGED_CREATE`) quando o alvo é relativo, existe, fica dentro do volume (mesma raiz) e o texto sobrevive à ida e volta exata pelo Windows. Em qualquer outra situação (alvo absoluto, inexistente, que sai do volume, texto com `//` ou `..` irregular) cai no `LX_SYMLINK` do formato WSL, que o loader entende e o Windows não segue. `readlink` devolve o texto original do Linux nos dois casos; `O_NOFOLLOW` em link nativo dá `ELOOP`; `unlink` de link para diretório remove o link, não o alvo. Se o Windows negar a criação por falta de privilégio (erro 1314), o convidado recebe `EPERM` e o erro vai ao desenvolvedor. **Limite:** o caminho `EPERM` não foi testado, porque nesta máquina a criação sempre é permitida. Teste: `tests/links.rs`.
- **Limites:** valem pelo Job Object. O loader roda o convidado no AppContainer dentro do Job (`ELFO_LIMIT_MEMORY`, `ELFO_LIMIT_PROCESSES`; padrão 2 GB e 256 processos), sem mexer em ACL.
- Fora do modo imagem nada mudou: `loader <programa>` com `ELFO_ROOT` e `ELFO_TMPFS` continua como antes.
- Teste: `tests/imagem.rs` (build e run em OCI, Compose de execução com `image:` relativa, volumes rw e ro, env, workdir, Cmd da imagem e troca por `command`, busybox dinâmico com `ld-musl` vindo da camada, recusa de imagem, manifesto e digest inválidos) e unitários em `src/imagem.rs` (camadas, whiteouts, mescla) e `src/tar.rs`.

### Benchmark PHP: Elfo x Kiri (pós degrau 8b)
Mesmo binário nos dois lados: `php83` 8.3.36 da fixture do Alpine. Elfo roda direto no Windows (release). Kiri roda o mesmo binário com `chroot` dentro de um container `alpine` (kernel WSL2 do Kiri). Mediana de 3 execuções; tempo interno do PHP em ms, exceto startup.

| Carga | Elfo | Kiri | Traps `fs:` no Elfo | Observação |
|---|---|---|---|---|
| Startup (`php -r 1;`) | 81 ms | 90 ms | 21 mil | Kiri inclui o chroot |
| CPU (3M iterações) | 16 | 15 | ~0 extra | user puro, sem overhead |
| Chamadas de função (1M) | 12 | 11 | ~0 extra | user puro |
| Syscall (200 mil `getmypid`) | 336 | 15 | 421 mil | gargalo |
| I/O (2000 `file_put_contents`) | 222 | 3 | 79 mil | Kiri em tmpfs; Elfo grava no NTFS |

Referência, PHP 8.4.26 nativo do Windows (não é o mesmo binário): CPU 31 ms, `getmypid` 3 ms (função interna, sem syscall), I/O 182 ms.

Conclusão: o Elfo empata em código de usuário e perde em chamadas ao sistema. Os trampolins estão funcionando (syscalls não geram trap, `sys=3` só no startup). O custo está nos acessos `fs:` do musl (`errno` e ponteiro de thread), que ainda são emulados por int3 + VEH, a ~1 µs cada. `getpid` faz ~2 deles e `time()` faz ~4. Com `ELFO_NO_TRAMP=1` o tempo de syscall não muda (496 contra 505 ms), o que confirma que o gargalo não é o caminho de syscall.

Atualização (acesso fs: pelo TEB): a base de fs do Linux passou a ficar em `gs:[0x28]` (ArbitraryUserPointer do TEB, por thread). Os acessos absolutos `fs:[disp]` viram trampolins que carregam essa base num registrador livre, refazem a instrução e restauram o registrador (sem tocar nas flags). Resultado no PHP: zero traps `fs:` nas cargas de CPU, chamadas e syscalls (eram 421 mil em `getmypid`). `getmypid` caiu de 336 ms para 3 ms (Kiri: 15 ms). Formas com base ou índice variável continuam em int3. I/O (208 ms) continua caro: é o próximo gargalo, e o princípio é que `open`/`write`/`close` virem chamadas diretas às APIs de arquivo do Windows.

### Medição: NTDLL puro x Win32 em arquivo e rede (2026-12-11)

Pedido: ir direto ao NTDLL onde o Elfo perder feio. Antes de reescrever, medi o piso de cada camada (3 mil repetições, mediana de duas rodadas, NTFS local, programa Rust nativo).

| Operação | Win32 / std | NTDLL direto |
|---|---|---|
| open + close de arquivo existente | 15,0 µs | 14,7 a 15,2 µs |
| open + read 4 KB + close | 20,1 µs | 20,1 a 20,6 µs |
| criar + escrever + fechar (`OVERWRITE_IF`) | 88 a 90 µs | 91 a 94 µs |
| read 4 KB de arquivo aberto | 1,3 µs | 1,0 a 1,1 µs |

Leitura: `CreateFileW` e `NtCreateFile` empatam. A camada Win32 não custa nada aqui; o custo é o NTFS (criar e fechar arquivo). Os ~73 µs por `file_put_contents` do Elfo em disco já estão no piso. Trocar `open`/`read`/`write` por `Nt*` não rende ganho mensurável; o que rende é não ir ao disco (arquivo em RAM, camada da imagem, degrau 8b), onde o Elfo mede 1 ms contra 147 ms.

Rede (ida e volta TCP de 4 bytes no loopback, `TCP_NODELAY`, duas threads, 20 mil repetições): Elfo 21,9 µs; o mesmo laço em Winsock nativo 18,1 µs. O convidado paga 3,8 µs por volta (4 syscalls), ou 17% acima do piso do TCP do Windows. Ir ao AFD (`NtDeviceIoControlFile`) cortaria, no máximo, parte desses 3,8 µs, numa interface não documentada. Não vale o risco sem uma carga em que o Elfo perca feio.

Pipe (ida e volta de 4 bytes entre duas threads, 20 mil repetições): Elfo 3,1 µs; `CreatePipe` nativo do Windows 8,6 a 10,4 µs. O pipe do Elfo, em memória, já é de 2,8 a 3,4 vezes mais rápido que o do Windows; ir ao NTDLL não tem o que ganhar ali.

Regra daqui em diante: migrar para `Nt*` o que a medição mostrar lento (como foi com a memória, o `fs:` e o fork), e manter o resto até aparecer o número. Pendente na camada de objetos (eventos, esperas, `DuplicateHandle`, `CreatePipe`): medir antes. Teste de teto: `tests/rede.rs::pingpong_tcp_dentro_do_teto`; fixture `fixtures/musl/pingpong.c`.

### Permissões virtuais (sem EA do NTFS)

- **Onde ficam:** modo, uid e gid dos arquivos do disco ficam numa tabela na memória comum da árvore (`src/files/permissoes.rs`), ordenada pela identidade do NTFS (`FileId` + data de criação). Sobrevive a `rename`; hardlinks dividem o registro; um id reaproveitado não herda o modo de um arquivo apagado. O `stat` consulta a tabela (sem trava se nada foi definido) antes do EA do WSL, que continua sendo lido para arquivos que já o tinham, mas nunca mais é gravado.
- **Só o que foge do padrão:** arquivo 0755 e diretório 0755 como root não geram registro.
- **Persistência:** log de registros de 32 bytes no fluxo alternativo da pasta de cada raiz (`<raiz>:elfo.perms`), invisível em listagem e levado junto com o disco. Lido ao registrar a raiz (a do loader e cada volume) e compactado na leitura quando tem muito registro velho. Volume sem fluxos (FAT, alguns compartilhamentos) fica só com a tabela em memória.
- **Medido:** criar + gravar 1 byte + fechar, 3000 arquivos no C:, de 121,7 para 89,9 µs por arquivo (o resto é o NTFS). `chmod`, `chown` e `mkdir` com modo deixaram de abrir o arquivo para escrita.
- **Limites conhecidos:** dois loaders independentes na mesma raiz só veem o que o outro gravou na próxima partida (a trava entre loaders vem com o cache em arquivo); registro de arquivo apagado fica no log até a compactação.
- Teste: `tests/permissoes.rs` (persistência entre execuções, rename, hardlink, setuid, FIFO, dono, filho do fork).

## Limitações conhecidas (vale para todos os degraus)
- Desmontagem linear (iced-x86): dados dentro de seção de código podem ser decodificados errado.
- A pilha de guest roda com o VEH no mesmo stack.
- Arquivo mapeado não pode ser cortado por um processo de fora do loader enquanto a view existe (o Windows recusa a operação a quem tenta).
- `ptrace` devolve `EPERM`, como um contêiner Docker sem `CAP_SYS_PTRACE` (depuradores não funcionam, como lá).
- `mq_notify` com `SIGEV_THREAD` funciona (protocolo do musl/glibc: soquete netlink + cookie, entregue também entre processos). `unshare(CLONE_NEWPID | CLONE_NEWNET)` devolve `EPERM` (o contêiner inteiro já é um namespace de pids; não há um segundo nível).
- `connect` não bloqueante funciona em processo filho (a conexão corre numa thread; `poll`, `SO_ERROR` e `EISCONN` seguem o Linux).
- Futex PI não eleva a prioridade do dono: sem escalonamento de tempo real (que o Docker também nega sem `CAP_SYS_NICE`) a herança não tem efeito observável. `SIGSTOP` durante o corte de arquivo mapeado ainda dá `EBUSY` após 2 s.
- Rede do AppContainer: saída liberada por capacidades; o acesso ao próprio host (127.0.0.1 ou IP local) fica bloqueado pelo isolamento de loopback do Windows, a menos que o administrador rode `CheckNetIsolation LoopbackExempt`. Entre processos do próprio contêiner o loopback funciona.


### Benchmark de arquivo: disco x RAM x tmpfs (pós degrau 8b)

Medição com `php_ms` (tempo interno do PHP), mediana de 3 rodadas. Arquivo com arquivo: o Elfo em RAM usa `ELFO_TMPFS=/tmp` e o Kiri usa `--tmpfs /rootfs/tmp`.

| Carga | Elfo disco (NTFS) | Elfo RAM | Kiri tmpfs |
|---|---|---|---|
| I/O (2000 `file_put_contents`, arquivo recriado) | 147 ms | 1 ms | 3 ms |
| CPU / chamadas / syscalls | 17 / 11 / 3 ms | 16 / 12 / 3 ms | 15 / 11 / 14 ms |

Leitura: em RAM, o Elfo fica na frente do Kiri em I/O. Em disco, o custo é o NTFS (abrir e fechar arquivo), e o piso medido é ~55 µs por par `open`+`close`. Esse é o número que o manifesto e o cache de handles precisam atacar.

## FIFO

`mkfifo`/`mknod(S_IFIFO)` no disco e no temp FS. O anel de 64 KiB e as contagens de leitores e escritores por processo ficam na memória comum (`src/files/fifo.rs`), então vale entre processos sem parentesco. `open` com encontro (leitor espera escritor e vice-versa), `O_NONBLOCK` (ENXIO, EAGAIN), EOF sem escritor, `EPIPE`/SIGPIPE sem leitor, escrita atômica até `PIPE_BUF`, poll/epoll, `FIONREAD`, `SCM_RIGHTS`. Um processo morto sem avisar deixa de contar assim que sai da árvore. Teste: `tests/fifo.rs`.

## chroot

`chroot(2)` troca a raiz do convidado (`Table::jail`). Por dentro circulam caminhos completos; o `..` e os links absolutos não passam da raiz (`ops::percorre`), `getcwd` e `/proc/self/fd` mostram o caminho sem ela e o filho do fork herda. Como no Linux sem montagens, `/proc` e `/dev` não aparecem dentro da jaula a menos que existam nela. Teste: `tests/chroot.rs`.

## inotify

`inotify_init/init1/add_watch/rm_watch` (`src/files/inotify.rs`). Quem muda arquivo no loader (qualquer processo da árvore) avisa as vigias, que ficam na memória comum com uma fila por instância: `IN_CREATE`, `DELETE`, `MODIFY`, `ATTRIB`, `ACCESS`, `OPEN`, `CLOSE_*`, `MOVED_FROM/TO` (com cookie), `MOVE_SELF`, `DELETE_SELF`, `IGNORED`, `ISDIR`, `ONESHOT`, `MASK_ADD`, `ONLYDIR`, `DONT_FOLLOW`. Eventos repetidos seguidos se juntam e a fila cheia vira `IN_Q_OVERFLOW`. O custo só existe depois do primeiro `inotify_init` da árvore. As vigias seguem o nome (e o rename de um diretório leva as vigias de dentro). Mudanças feitas por fora do loader (outro programa do Windows) não geram evento. Teste: `tests/inotify.rs`.

## IPC SysV, filas POSIX e unshare

`src/sysv.rs`. Memória compartilhada (`shmget/shmat/shmdt/shmctl`), semáforos (`semget/semop/semtimedop/semctl`, com `SEM_UNDO` desfeito na saída) e filas de mensagens (`msgget/msgsnd/msgrcv/msgctl`), mais as filas POSIX (`mq_open/unlink/timedsend/timedreceive/notify/getsetattr`, que são descritores e entram no `poll`). O registro de chaves e todos os objetos ficam na memória comum da árvore; a memória compartilhada é um arquivo em RAM mapeado em cada processo (por isso `IPC_RMID` espera o último `shmdt` e `shm_nattch` conta processos). Quem espera (semáforo, `msgrcv`, `mq_receive`) acorda com `EIDRM` se o objeto some. `mq_notify` com `SIGEV_SIGNAL` e `SIGEV_NONE`; `SIGEV_THREAD` devolve `ENOSYS`.

`sethostname`/`setdomainname` e `/proc/sys/kernel/{hostname,domainname,osrelease,ostype,version}`. `unshare`: `CLONE_NEWUTS` e `CLONE_NEWIPC` separam de verdade (nome do host próprio; chaves e ids de IPC próprios); `NEWNS`, `NEWUSER`, `NEWCGROUP`, `FS`, `FILES`, `SYSVSEM` são aceitos sem efeito visível; `NEWPID` e `NEWNET` dão `EPERM` (um segundo namespace de pids dentro do contêiner não existe). Testes: `tests/sysv.rs`.

## /proc: tipos de entrada

`getdents` de `/proc`, `/proc/self` e `/proc/self/fd` devolve `DT_LNK` para o que é link (`self`, `mounts`, `exe`, `cwd`, `root`, cada `fd/N`), `DT_DIR` para diretórios e `DT_REG` para o resto; `lstat` de `/proc/self` é link e `readlink` dá o pid. `/proc/self/exe` é sempre o caminho completo do executável no convidado (resolvido na carga e em cada `execve`, inclusive por caminho relativo). Teste: `tests/proclinks.rs`.

- **Dependências no lugar de código próprio:** `tar` (leitura e escrita de camadas; nome longo sai como GNU `L`, não mais pax, então os digests de camadas geradas antes mudam), `serde_json` (manifestos) e `saphyr` (Compose). O SHA-256 continua no BCrypt do Windows (`src/sha256.rs`): já é a API do sistema, sem dependência, e vale a regra de ir direto ao nível do sistema.

### Protótipo: o que funciona dentro de um AppContainer (`examples/ac_proto.rs`, 2026-12-11)

Não faz parte do loader. O pai (sem sandbox) cria handles e os passa ao filho, lançado no AppContainer `elfo.proto`. Resultado medido, sem capacidades de rede:

| Teste | Resultado |
|---|---|
| Abrir arquivo do host por caminho | negado (esperado) |
| `ReadFile`/`WriteFile` em handle herdado do pai | funciona; grava no arquivo de verdade; seek + read de 4 B = 1,3 µs, o piso do Windows |
| Criar arquivo novo na pasta do host, mesmo com handle da pasta herdado | negado (`0xC0000022`): o handle de pasta não dá direito de criar |
| Seção compartilhada herdada e seção anônima própria | funcionam |
| `RtlCloneUserProcess` (o fork do Elfo) dentro do AppContainer | funciona |
| Pipe anônimo; TCP em loopback entre threads do mesmo AppContainer | funcionam, sem capacidade de rede |
| `CreateProcess` de dentro do AppContainer | falhou com acesso negado; o loader não usa `CreateProcess` fora do `sandbox.rs` (fork é clone, exec é no mesmo processo), então não bloqueia |
| Fila em memória compartilhada pai e filho, espera ativa | 0,06 a 0,10 µs por ida e volta (queima um núcleo) |
| Mesma fila com eventos do Windows | 4,8 a 5,0 µs por ida e volta |

Leitura: o desenho com broker é viável e foi implementado (degrau 5). O loader inteiro roda dentro do AppContainer; volumes, fork, sockets, travas e mmap foram validados em `tests/imagem.rs`.
