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

## Chromium e Playwright

O Chromium sem janela funciona, sozinho ou com o Playwright, desde que iniciado como o Docker exige:

```powershell
elfo run --rm minha-imagem-playwright chrome-headless-shell --no-sandbox --disable-gpu --dump-dom https://example.com
```

- `--no-sandbox` é obrigatório, como no Docker sem `--cap-add SYS_ADMIN` ou `--security-opt seccomp=unconfined`: um contêiner não pode criar namespaces de usuário. Sem ele o Chromium termina com `Running as root without --no-sandbox is not supported` ou, com outro usuário, `No usable sandbox!`. O Playwright já passa a opção, a menos que `chromiumSandbox` seja `true`. No Elfo essas duas opções não fazem o sandbox funcionar.
- `/dev/shm` tem 64 MiB. Para páginas pesadas use `--shm-size 1g`, `--ipc=host` ou a opção `--disable-dev-shm-usage` do Chromium.
- Com `--memory`, dê 1 GB ou mais: os arquivos que o contêiner grava na sua raiz também contam.
- Mensagens sobre D-Bus, udev, `vaapi` e Bluetooth são normais em um contêiner, e o Chromium continua.

## Uma syscall não está implementada

O Elfo implementa parte da superfície de chamadas de sistema do Linux. Se um programa falha por falta de uma syscall ou de um recurso, veja [Compatibilidade](compatibility.md). Use `LOADER_TRACE` para ver a chamada que falha.

## Processos órfãos e registros obsoletos

- O Job Object mata todos os processos de um contêiner quando o job é fechado, então os contêineres não devem sobreviver ao loader que os iniciou.
- Os registros em `ELFO_HOME\run\<pid>` de processos que não existem mais são limpos na próxima vez que o Elfo listar contêineres, e esses contêineres são registrados com o código de saída 137.
- Se precisar limpar manualmente, pare o contêiner com `elfo kill <name>` ou `elfo rm -f <name>`.

## `fork` ou `open` falha com "Cannot allocate memory"

Os processos de um contêiner compartilham uma área de memória de tamanho fixo para o que todos enxergam (nomes dos arquivos em RAM, arquivos abertos, sockets, processos). Quando ela enche, `fork`, `open`, `mkdir`, `link`, `rename` e afins devolvem `ENOMEM` e o contêiner segue rodando; encerre processos ou remova arquivos para liberar espaço. Um processo que morre dentro do loader imprime a mensagem e termina como por `SIGABRT` (código de saída 134), sem parar os outros.

## Antivírus

O Elfo reescreve código de máquina na memória e executa um vectored exception handler, o que alguns produtos de segurança podem sinalizar. Se um produto bloquear ou deixar o loader lento, adicione uma exclusão para a pasta do `elfo.exe`. Esta é uma precaução geral; o repositório não documenta um produto específico.

## Erros de memória no convidado

Um convidado que acessa memória além do fim de um arquivo mapeado ou fora de qualquer mapeamento recebe `SIGBUS` ou `SIGSEGV`, como no Linux; sem handler, morre com código de saída 135 ou 139. Execute com `LOADER_TRACE` para encontrar o acesso. Em um contêiner com limite de memória, um processo que morre com 137 foi morto pelo OOM killer.

## O contêiner não alcança outro serviço

- Os serviços devem compartilhar uma rede, e nenhum deles pode usar `network_mode: none`.
- Use o nome do serviço ou um alias, não um IP: sem `ipv4_address`, o contêiner recebe um endereço livre da sub-rede, que pode mudar.
- Um serviço que não está escutando produz "connection refused".
