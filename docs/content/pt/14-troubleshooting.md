---
title: Solução de problemas
section: Referência
---

# Solução de problemas

## Caminhos que começam com / são reescritos (Git Bash)

O Git Bash converte argumentos como `/nonexistent` em `C:/Program Files/Git/nonexistent`. Desative a conversão:

```bash
export MSYS_NO_PATHCONV=1
elfo fixtures/alpine/busybox ls /nonexistent
```

O PowerShell não faz isso.

## Um contêiner não consegue ler ou gravar em uma pasta do host

O convidado só alcança arquivos do host por meio de volumes e bind mounts declarados (veja [Isolamento](isolation.md)). Um caminho fora deles falha com um erro de acesso. Verifique se:

- A pasta está listada em `volumes` (ou `--volume`, `--mount`).
- O caminho é absoluto e não usa `..`.
- Um link simbólico dentro do volume não aponta para fora dele.

O AppContainer também precisa executar o executável do loader a partir de um local que ele consiga ler. Para isso, o Elfo copia o `elfo.exe` para a pasta do perfil do AppContainer. Se você vir um erro de acesso ao iniciar um contêiner, tente `ELFO_SANDBOX=1` (apenas Job Object) para descobrir se o AppContainer é a causa.

## Depuração com o isolamento desligado

```powershell
$env:ELFO_SANDBOX = "0"
elfo run app.tar
```

`ELFO_SANDBOX=0` remove o AppContainer e o Job Object. Use-o para separar um problema de isolamento de um problema de tradução e depois religue o isolamento.

## Rastreamento

```powershell
$env:LOADER_TRACE = "1"
elfo fixtures\alpine\busybox echo hi 2> trace.log
```

O loader imprime linhas `[trace]` no stderr. Para comparar os dois caminhos de interceptação, defina `ELFO_NO_TRAMP=1`.

## Uma syscall não está implementada

O Elfo implementa parte da superfície de chamadas de sistema do Linux. Se um programa falha por falta de uma syscall ou de um recurso, veja [Compatibilidade](compatibility.md). Como no Linux, nada é impresso: o programa recebe um errno, em geral `ENOSYS`. Defina `LOADER_TRACE` para ver a chamada.

## Um programa termina na hora, ou não recebe entrada

Sem `-i` o programa do `run` não recebe entrada, como no Docker: um shell ou um programa que lê um pipe (`... | elfo run`) precisa de `-i`, e um shell em um terminal, de `-it`.

## "another version of Elfo started it, restart it with this one"

O contêiner foi iniciado por outra versão do Elfo. Pare-o e inicie-o com esta. Veja [Contêineres de outra versão](containers.md#contêineres-de-outra-versão).

## Processos órfãos e registros obsoletos

- Os processos de um contêiner terminam com o primeiro deles, também com `ELFO_SANDBOX=0`. Nos outros modos o Job Object também os encerra com o lançador. O cliente ou a janela que iniciou o contêiner pode sumir: o contêiner continua.
- Os registros em `ELFO_HOME\run\<pid>` de processos que não existem mais são limpos na próxima vez que o Elfo listar contêineres, e esses contêineres são registrados com o código de saída 137.
- Se precisar limpar manualmente, pare o contêiner com `elfo kill <name>` ou `elfo rm -f <name>`.

## `fork` ou `open` falha com "Cannot allocate memory"

Os processos de um contêiner compartilham uma área de memória de tamanho fixo para o que todos enxergam (nomes dos arquivos em RAM, arquivos abertos, sockets, processos). Quando ela enche, `fork`, `open`, `mkdir`, `link`, `rename` e afins devolvem `ENOMEM` e o contêiner segue rodando; encerre processos ou remova arquivos para liberar espaço. Um processo que morre dentro do loader imprime a mensagem e termina como por `SIGABRT` (código de saída 134), sem parar os outros.

## Um diretório de um volume não pode ser renomeado, ou um nome some por um instante

O NTFS recusa renomear um diretório enquanto algo nele está aberto (`STATUS_ACCESS_DENIED`, 0xC0000022). O Elfo tira do caminho o que os processos do contêiner têm aberto, renomeia o diretório e põe tudo de volta; assim, no NTFS, `rename` funciona como no Linux. O que resta:

- Um arquivo que um programa do Windows abriu sem `FILE_SHARE_DELETE` (muitos editores e o Office fazem isso) não pode ser movido: após uns 50 ms o convidado recebe `EBUSY`. Feche o programa, ou o arquivo nele.
- Outros sistemas de arquivos (FAT, exFAT, alguns compartilhamentos de rede) não têm esses passos: um diretório com um arquivo aberto dá `EACCES`, e os arquivos de `O_TMPFILE` não podem receber um nome.
- `RENAME_EXCHANGE` de dois arquivos nunca deixa um nome sem arquivo. Com um diretório, e ao renomear um diretório em uso, são vários passos: os processos dos contêineres esperam pelo último, mas um programa do Windows pode ver um nome faltando. Se o processo que o faz terminar entre dois passos, a anotação que ele deixou ao lado dos nomes é usada para concluir ou desfazer a operação no próximo olhar: um nome que faz falta, ou a listagem da pasta dele (dois arquivos, que mantêm seus nomes o tempo todo, são resolvidos nessa listagem). Uma queda de energia pode perder essa anotação, e então algo fica com um nome que começa com `.elfo~` no topo do volume, que o convidado não vê: renomeie de volta pelo Windows.
- Um arquivo que um programa do Windows mantém aberto sem deixar que outros o apaguem (sem `FILE_SHARE_DELETE`) fica com o nome: o NTFS recusa `unlink`, renomeá-lo, renomear outro arquivo por cima e renomear uma pasta acima dele, por todas as chamadas que tem, e o convidado recebe `EBUSY`. O Linux tiraria o nome na hora. Um programa que compartilha a exclusão, como os arquivos dos contêineres são abertos, não muda nada do que o Linux faz.
- Um segundo nome para um link de diretório (`ln` de um link simbólico, `linkat`): quando o Elfo pode criar links nativos do Windows (Modo de Desenvolvedor ou administrador), o NTFS recusa um segundo nome para eles. O link é antes trocado por um que só o Elfo segue, com o mesmo destino, dono e datas. Não é um passo atômico só, e a partir daí os programas do Windows não seguem esse link.

## Antivírus

O Elfo reescreve código de máquina na memória e executa um vectored exception handler, o que alguns produtos de segurança podem sinalizar. Se um produto bloquear ou deixar o loader lento, adicione uma exclusão para a pasta do `elfo.exe`. Esta é uma precaução geral; o repositório não documenta um produto específico.

## O primeiro acesso aos arquivos de um volume é lento

Um programa que percorre muitos arquivos de um volume ou de um bind mount leva milissegundos por arquivo na primeira vez e uma fração disso na segunda. Em geral é um verificador de arquivos em tempo real no host, que examina cada arquivo quando ele é aberto pela primeira vez depois de gravado. Os arquivos da imagem não passam por ele um a um, porque o contêiner os tem na memória.

Para saber, leia a mesma pasta duas vezes com um programa nativo do Windows: se a primeira passagem dele também for lenta e a segunda rápida, o tempo é do verificador e não do Elfo. `LOADER_TRACE=calls` mostra o mesmo dentro do contêiner: o tempo está nas aberturas (chamada 257), e só na primeira execução.

Deixar uma pasta fora da verificação, ou manter os volumes em um Dev Drive, é uma decisão do administrador da máquina.

## Muitos processos ao mesmo tempo nos arquivos de um volume

O Windows abre os arquivos de uma mesma pasta um após o outro. Na máquina usada nestas medições, programas comuns do Windows abrem de 22.000 a 24.000 arquivos por segundo da mesma pasta, sejam 8 ou 16 processos, e com uma pasta para cada processo 73.000 com 8 e 126.000 com 16. Mudar arquivos (criar, gravar, fechar) é limitado no volume inteiro: com uma pasta cada, 8 processos comuns do Windows fazem juntos 2,9 vezes o que um faz.

Um contêiner tem os mesmos limites em um volume nomeado ou em um bind mount. Distribua por várias pastas os arquivos que os processos leem ao mesmo tempo, por exemplo uma por worker, e mantenha na memória os arquivos que são criados e descartados: a raiz do contêiner e um `tmpfs` não têm esse limite.

## Erros de memória no convidado

Um convidado que acessa memória além do fim de um arquivo mapeado ou fora de qualquer mapeamento recebe `SIGBUS` ou `SIGSEGV`, como no Linux; sem handler, morre com código de saída 135 ou 139. Execute com `LOADER_TRACE` para encontrar o acesso. Em um contêiner com limite de memória, um processo que morre com 137 foi morto pelo OOM killer.

Um programa que recebe a resposta de que não há memória (`ENOMEM`, ou `EAGAIN` para uma thread nova) sem ter limite próprio está no limite de um Job do Windows em volta do Elfo ou no do arquivo de paginação da máquina.

## Um contêiner com limite de memória morre com 137 ao gravar arquivos

Os arquivos que um contêiner grava na própria raiz não contam no `--memory`, como o cache de páginas não conta no Linux: eles ocupam RAM e arquivo de paginação do Windows, então um contêiner pode gravar arquivos maiores que o limite enquanto o Windows tiver espaço. O que conta, como no Linux, é o conteúdo de um `tmpfs`, de `/dev/shm` ou de um memfd, além da memória anônima compartilhada: um processo que grava ali mais do que cabe no limite é morto com código de saída 137. Um programa que grava arquivos temporários grandes em um desses lugares precisa de um limite maior, ou dos arquivos na raiz do contêiner ou em um volume.

## O contêiner não alcança outro serviço

- Os serviços devem compartilhar uma rede, e nenhum deles pode usar `network_mode: none`.
- Use o nome do serviço ou um alias, não um IP: sem `ipv4_address`, o contêiner recebe um endereço livre da sub-rede, que pode mudar.
- Um serviço que não está escutando produz "connection refused".
