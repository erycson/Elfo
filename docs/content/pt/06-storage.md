---
title: Armazenamento
section: Conceitos
---

# Armazenamento

O Elfo tem dois mundos de dados: o sistema de arquivos do próprio convidado (na RAM, no caso de um contêiner) e o disco do host (volumes e bind mounts). Esta página explica como cada um funciona e como eles se conectam.

## Princípios

- A memória do convidado é memória da aplicação. Um arquivo em RAM e um `mmap` sobre ele vivem na memória do loader e desaparecem quando o processo termina. Nada disso vai para um arquivo do host, exceto a camada gravável de um contêiner, salva para que `stop` e `start` a mantenham.
- Uma gravação em um arquivo do convidado que vive em disco grava no disco real, com o comportamento de um arquivo real.
- Operações que correspondem 1:1 ao Windows vão direto para o Windows. Apenas o que falta no Windows é simulado.

## Modo standalone

Com `loader <program>`, a raiz do convidado é a pasta do programa, ou a pasta em `ELFO_ROOT`. Tudo fica em disco, a menos que você peça de outra forma com `ELFO_TMPFS`, uma lista separada por vírgulas de prefixos de caminho do convidado mantidos na RAM:

```powershell
$env:ELFO_TMPFS = "/tmp,/run"
elfo fixtures\alpine-dyn\busybox sh -c "echo x > /tmp/a"
```

Um valor `/` coloca tudo na RAM. Se `ELFO_TMPFS` estiver ausente, tudo fica em disco.

## Modo contêiner

Em `elfo run <image>`, o sistema de arquivos da imagem é carregado na memória do loader. Um contêiner com registro (`run` com opções, `create`, Compose) salva o que altera como camada gravável (`layer.tar` e `layer.changes`), então `stop` e `start` o mantêm; `rm` e `--rm` a descartam. A forma curta `elfo run <image>` não guarda nada. Até lá, as alterações ocupam espaço do arquivo de paginação do Windows, não a memória de `-m`: um contêiner pode gravar arquivos maiores que o seu limite, desde que o Windows tenha espaço para eles (RAM mais arquivo de paginação). Para compartilhar dados ou mantê-los após o `rm`, monte um volume ou um bind mount.

### Volumes

| Tipo | Sintaxe | Local no host |
| --- | --- | --- |
| Volume nomeado | `name:/path` | `ELFO_HOME\volumes\<name>` |
| Bind mount | `D:\data:/path`, ou a forma longa `type: bind` | A pasta do host indicada |
| Volume anônimo | `VOLUME` da imagem, ou `-v /path` | `ELFO_HOME\volumes\<nome de 64 hex>` |
| tmpfs | `tmpfs: /path`, `--tmpfs /path` | Somente RAM |

Regras:

- O nome de um volume nomeado não pode ser vazio, não pode conter `/`, `\` ou `:` e não pode começar com ponto. Na sintaxe curta, uma origem sem barra nem letra de unidade é um volume nomeado; uma letra de unidade como `D:\data` indica um caminho.
- Um volume anônimo é um volume comum com um nome de 64 dígitos hexadecimais, listado por `volume ls`. Ele exige um contêiner nomeado. O `rm` o mantém; `rm -v` ou `--rm` o remove.
- Um `VOLUME` de imagem vira um volume anônimo, a menos que já exista algo montado ali.
- Montagens tmpfs são diretórios na RAM, com modo 1777 por padrão. As opções `size`, `mode`, `uid` e `gid` são aplicadas; as outras flags de montagem não mudam nada. O conteúdo delas não entra na camada gravável.
- Montagens somente leitura são respeitadas.
- As montagens aparecem como no Docker em `/proc/mounts`, `/proc/self/mountinfo`, `df`, `statfs` e `st_dev`: a raiz overlay, `/proc`, `/dev`, `/sys`, o cgroup, `/dev/shm` com o seu tamanho, os volumes e bind mounts, `/etc/hosts`, `/etc/hostname`, `/etc/resolv.conf` e cada tmpfs (metade da memória quando não tem `size`).

### Copy-up

Quando um volume nomeado ou anônimo (em `ELFO_HOME\volumes`) está vazio, não é somente leitura e não tem cache, o Elfo o preenche com o conteúdo da imagem para aquele ponto de montagem, como o Docker faz. Bind mounts e volumes somente leitura nunca são tocados.

Contêineres que rodam ao mesmo tempo e montam o mesmo volume ou pasta se encontram ali como no Linux: FIFOs, sockets Unix (inclusive `SO_PEERCRED` e descritores passados com `SCM_RIGHTS`, entre eles um epoll com o que ele observa), observações `inotify` e o modo e o dono definidos com `chmod` e `chown`. Um nome de socket abstrato pertence ao namespace de rede, então só os contêineres que compartilham um o alcançam. Descritores `memfd`, `eventfd`, `timerfd`, `inotify` e de filas de mensagens POSIX também passam: quem recebe compartilha o mesmo conteúdo, mapeamento, contador, observações ou fila, mesmo depois que o remetente termina. Um arquivo do sistema de arquivos em memória do próprio contêiner (um `tmpfs` ou `/dev/shm` que ele não compartilha) também passa: a partir daí os dois contêineres têm o mesmo arquivo, inclusive mapeamentos e posição, e o nome continua no do remetente. Um arquivo de um volume NFS e um dispositivo de som também passam, até para um contêiner que não tem nenhum dos dois. Como no Linux, um epoll que vários processos têm, depois de `fork` ou por `SCM_RIGHTS`, é um conjunto só: o que um deles registra, altera, remove ou consome como one-shot vale para todos.

O que um programa do Windows muda num bind mount (um editor salvando um arquivo, `git checkout`, um build) gera eventos `inotify` nos contêineres que o observam, então observadores de arquivos e hot reload funcionam: `IN_CREATE`, `IN_MODIFY`, `IN_CLOSE_WRITE`, `IN_ATTRIB`, `IN_DELETE`, `IN_MOVED_FROM` e `IN_MOVED_TO`. O Windows não informa quando um arquivo é aberto ou fechado, então nessas mudanças o `IN_OPEN` vem com a primeira escrita e o `IN_CLOSE_WRITE` depois de o arquivo ficar quieto por 100 ms; uma mudança só de datas que as deixa iguais é informada como escrita. Quando um programa do Windows põe outra pasta no lugar de uma que um contêiner estava usando, os modos da nova valem depois de no máximo um décimo de segundo.

### Opções do driver de volume

`docker volume create --opt` e o `driver_opts` do Compose aceitam o que o driver `local` do Docker aceita:

| Opções | Montagem |
| --- | --- |
| `type=tmpfs`, `o=size=,mode=,uid=,gid=` | Memória, compartilhada pelos contêineres que montam o volume ao mesmo tempo (o primeiro o preenche com o que a imagem dele tem ali); some quando o último para |
| `type=none`, `o=bind`, `device=<pasta>` | A pasta do host |
| `type=cifs`, `device=//servidor/compartilhamento[/dir]`, `o=username=,password=,domain=,addr=,vers=,port=` | O compartilhamento do Windows, pelo cliente SMB do Windows; sem `username`, as credenciais da sua sessão. Um `port` diferente de 445 exige Windows 11 24H2 ou Server 2025. O Windows negocia o dialeto mais novo que os dois lados têm: um `vers` mais novo que o do servidor faz a montagem falhar |
| `type=nfs` ou `nfs4`, `device=:/export`, `o=addr=,vers=,port=,mountport=,ro,soft,nolock` | O export do servidor, pelo cliente NFS do próprio Elfo (sem recurso do Windows nem administrador) |

Uma opção que o driver não conhece é recusada na criação.

#### NFS

O Elfo fala NFSv3 (com o protocolo de montagem e, para travas, o NLM) e NFSv4.0, 4.1 e 4.2, sobre TCP (o NFSv3 também sobre UDP, `proto=udp`) e sobre IPv4 ou IPv6 (`addr=fd00::1`, `proto=tcp6`), com `AUTH_SYS`; sem `vers`, tenta a versão 4 e depois a 3. A montagem é `hard`, a menos que se informe `soft`. O convidado vê os arquivos do servidor como estão a cada consulta, listagem e leitura, então o que outros clientes mudam aparece na hora; um export vazio recebe os arquivos que a imagem tem no ponto de montagem (a menos que haja `nocopy`); um arquivo removido enquanto aberto fica com um nome `.nfs…` até o último fechamento; travas `fcntl` e `flock` também são pedidas ao servidor. O que um programa escreve por um mapeamento compartilhado chega ao servidor em `msync`, `munmap`, `close` e na saída, e a cada 5 segundos. Quando o servidor reinicia, as travas mantidas são retomadas durante o período de carência dele (`CLAIM_PREVIOUS` e travas com reclaim na versão 4, reclaim do NLM na versão 3, percebido pela mudança do verificador de escrita). Na versão 4, quando o servidor informa os donos por nome em vez de número (`root@dominio`), `root` aparece como 0; os outros nomes, para os quais o cliente não tem tabela, aparecem como 65534. Como no Linux, a versão 4 sobre UDP é recusada.

##### Kerberos

Com `o=sec=krb5`, `krb5i` (mensagens assinadas) ou `krb5p` (mensagens cifradas), os pedidos usam `RPCSEC_GSS`; numa lista como `sec=krb5p:krb5i` vale a primeira. O Elfo tem o próprio cliente Kerberos, então o computador não precisa estar em um domínio, e lê de `ELFO_HOME` (padrão `%USERPROFILE%\.elfo`) os arquivos que um host Linux com Docker guarda em `/etc` e `/tmp`:

| Arquivo | O que é |
|---|---|
| `krb5.conf` | `default_realm`, o `kdc` de cada realm (sem ele, os registros `_kerberos._tcp` do realm no DNS), `[domain_realm]`, `permitted_enctypes` e `dns_lookup_kdc` |
| `krb5.keytab` | As chaves da máquina, usadas pelos pedidos do `root`: o principal `NOME$`, `root/…`, `nfs/…` ou `host/…`, escolhido como o `rpc.gssd` faz |
| `krb5cc_<uid>` | Um cache de credenciais (`kinit -c`) para os pedidos do usuário `<uid>`; usuário sem cache tem o acesso negado |

O principal do servidor é `nfs/<nome>`, em que o nome é o de `device` quando é um nome de domínio (`device=nfs.example.com:/export`), senão o que o DNS tem para o endereço. Os enctypes são `aes256-cts-hmac-sha1-96`, `aes128-cts-hmac-sha1-96`, `aes256-cts-hmac-sha384-192`, `aes128-cts-hmac-sha256-128`, `camellia256-cts-cmac` e `camellia128-cts-cmac`. Quando um KDC encaminha o cliente a outro realm (referral), o caminho é seguido, inclusive pelos realms intermediários de uma relação de confiança entre realms.

A máquina também pode provar quem é com um certificado (PKINIT), como faz a biblioteca Kerberos do `rpc.gssd`: `pkinit_identities` (`FILE:certificado,chave` ou `DIR:pasta`, em PEM, ou `PKCS12:arquivo`, com chave RSA ou ECDSA; um arquivo PKCS#12 é aberto com senha vazia, pois não há quem pergunte) e `pkinit_anchors`, em `[libdefaults]` ou no realm, com `pkinit_kdc_hostname` e `pkinit_dh_min_bits` quando preciso; caminhos relativos ficam em `ELFO_HOME`. É usado quando o KDC o oferece; o principal continua vindo do `krb5.keytab`.

## MAP_SHARED e write-back

Um mapeamento `MAP_SHARED` gravável de um arquivo em disco é gravado de volta no arquivo em `munmap`, `msync` e na saída do processo. Mapeamentos privados nunca fazem write-back.

## Arquivos em RAM

Arquivos em `ELFO_TMPFS` e o sistema de arquivos do próprio contêiner são arquivos em RAM. Um arquivo em RAM é uma lista de segmentos. Cada segmento é uma seção de paginação de `step` bytes, reservada antecipadamente com `SEC_RESERVE` e confirmada conforme o arquivo cresce. Os segmentos nunca se movem, então um mapeamento compartilhado coloca uma view por segmento.

Um arquivo que vem da imagem não é copiado para esses segmentos: ele é lido da imagem mapeada até que algo o altere.

`ELFO_GROWS` define o tamanho do segmento:

| Valor | Significado |
| --- | --- |
| `kb:N`, `mb:N`, `gb:N` | Tamanho do segmento, arredondado para cima até um múltiplo de 64 KB |
| não definido | `mb:2` |

Um valor inválido imprime `[loader] ELFO_GROWS invalid (<value>); using mb:2`.

Como a memória é devolvida:

- Remover um arquivo (unlink) e fechar seu último descritor ou mapeamento fecha suas seções.
- Um `ftruncate` que reduz o arquivo descarta segmentos inteiros.
- `fallocate` com `PUNCH_HOLE` descarta segmentos inteiros.
- `madvise(DONTNEED)` devolve páginas; `MADV_FREE` e `MADV_REMOVE` correspondem a `MEM_RESET` e a um hole punch.

Em uma medição registrada nas notas do projeto, o working set caiu de 262 MB para 6 MB após operações de arquivo em 256 MB. O kernel cobra cerca de `step/256` por arquivo (8 KB com `mb:2`). Um arquivo pode ter até 4 milhões de segmentos (8 TB com `mb:2`). O padrão `mb:2` foi o menor passo dentro de 10% do melhor resultado nessas medições; mapear repetidamente arquivos muito grandes se beneficia de um passo maior.

O estado dos arquivos em RAM vive em memória compartilhada pela árvore de processos e é herdado pelo `fork` no mesmo endereço, então os processos de um mesmo contêiner enxergam os mesmos arquivos em RAM. As seções que guardam o conteúdo pertencem a um processo por contêiner, que não tem thread e nunca roda; os demais as obtêm quando abrem um arquivo.

!!! note "Atualização com contêineres no ar"
    Contêineres iniciados por versões do Elfo que guardam estruturas diferentes na memória não compartilham IPC nem volumes `tmpfs`, e os seus sockets Unix não se encontram: para um, ninguém escuta no caminho nem no nome abstrato do outro (`ECONNREFUSED`), então também não passam descritores por `SCM_RIGHTS`. Travas de arquivos no disco, portas publicadas e endereços das redes são compartilhados por todas as versões desde a 0.2.3. Um volume `tmpfs` que um contêiner em execução de outra versão monta é recusado com uma mensagem, em vez de aparecer vazio. Reinicie os contêineres antigos depois de atualizar; veja [Contêineres](08-containers.md#contêineres-de-outra-versão).

## A extensão de cache

A chave `cache` é uma extensão do Elfo para bind mounts. Ela adiciona um cache write-back na frente de uma pasta do host, de modo que muitas gravações pequenas cheguem ao disco em lotes. É aceita apenas na sintaxe longa de volume:

```yaml
services:
  app:
    image: app.tar
    volumes:
      - type: bind
        source: D:\data
        target: /data
        cache: 8MB
```

| Forma | Significado |
| --- | --- |
| `cache: direct` | Sem cache |
| `cache: 8MB` (ou `1gb`, etc.) | Cache desse tamanho, log em disco |
| `cache: {size: 8MB, storage: file, path: ...}` | Forma de mapa. `size` é obrigatório. `storage` é `file` ou `ram`. `path` substitui o local do log. Chaves desconhecidas são um erro. |

Como se comporta:

- O log de write-back é, por padrão, `<volume>\.elfo\cache.bin` (magic `ELFOCAC1`) e fica oculto nas listagens de diretório.
- Uma gravação é confirmada assim que é registrada no log. Os dados são descarregados no arquivo em lotes coalescidos quando ocioso (200 ms), quando um registro tem mais de 1 s, quando o cache está cheio, em `fsync` e na saída.
- A capacidade do log é `max(size * 2, 256 KB)`.
- Se o loader morrer, a próxima montagem reproduz os registros válidos e imprime um aviso.
- Com `storage: ram`, o log fica na memória, então não há recuperação após uma falha.
- Mapear um arquivo com `mmap` desativa o cache para aquele arquivo, em todos os processos do contêiner. Hard links e o envio de descritores por `SCM_RIGHTS` gravam tudo e desativam o cache.
- Os processos enxergam as gravações uns dos outros, como no Linux. Um processo por vez guarda dados pendentes; outro que vá ler o volume pede a ele que grave antes. O `fork` grava tudo, e o próximo processo que escrever assume a vez. Enquanto vários processos usam o volume ao mesmo tempo, eles gravam direto.
- Um processo morto ou parado por um sinal não perde nada do que escreveu. Só a morte do contêiner inteiro deixa dados para a recuperação.

!!! note "Não protege contra queda de energia"
    O log torna possível a recuperação depois que o loader morre. Ele não protege contra perda de energia.

### Camada de nomes

Em um volume com cache, um arquivo criado por `open(O_CREAT)` nasce apenas na RAM. Ele chega ao disco após 1 s, quando o cache enche, em `fsync`, `mmap`, na saída ou em uma operação baseada em caminho. Um arquivo temporário que seja apagado antes nunca toca o NTFS.

## Estrutura de ELFO_HOME

`ELFO_HOME` tem como padrão `%USERPROFILE%\.elfo`.

| Caminho | Conteúdo |
| --- | --- |
| `images\<name:tag>.tar` | Imagens armazenadas. Caracteres inseguros em nomes de arquivo são gravados como `+`. Ao lado de cada tar: `.name` e `.meta` (ID e tamanho em cache). `<name:tag>.flat` é a cópia descompactada criada quando a imagem é executada. |
| `volumes\<name>` | Dados do volume nomeado |
| `meta\volumes\<name>.json`, `meta\networks\<name>.json` | Metadados de volumes e redes |
| `containers\<name>\` | `spec`, `state`, `log` (e `log.times`), `compose.json`, `layer.tar` e `layer.changes` (a camada gravável), `anon-volumes` (a lista dos seus volumes anônimos) |
| `layers\` | o que os contêineres em execução escreveram e ainda não está nos seus registros (fora do AppContainer, onde fica na pasta temporária do próprio contêiner) |
| `run\<pid>` | Registro dos contêineres em execução |
| `projects\<project>\...` | Arquivos que o Compose materializa para configs e secrets fornecidos como `content` ou `environment` |
| `events.jsonl` | Log de eventos |
| `auth.json` | Credenciais de registry |
| `tmp\` | Espaço de trabalho para builds |
