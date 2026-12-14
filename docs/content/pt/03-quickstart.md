---
title: Início rápido
section: Primeiros passos
---

# Início rápido

Esta página pressupõe que você compilou o `loader.exe` e baixou a fixture estática do BusyBox (veja [Instalação](install.md)). Os comandos são do PowerShell.

## 1. Executar um binário estático

`loader <program> [args...]` carrega um arquivo ELF e o executa. Um nome de subcomando como `run` ou `build` só é reconhecido quando o primeiro argumento não é um arquivo existente.

```powershell
loader fixtures\alpine\busybox echo hi world
```

Neste modo standalone, a raiz do convidado é a pasta do programa (ou `ELFO_ROOT`), e os arquivos que o programa grava vão para o disco real. Definir `ELFO_TMPFS=/tmp` mantém `/tmp` na RAM. Veja [Armazenamento](storage.md).

## 2. Construir uma imagem a partir de um sistema de arquivos raiz

Uma imagem pode ser construída a partir de uma pasta (o rootfs) mais um pequeno arquivo Compose que indica o entrypoint.

```powershell
# rootfs\bin\busybox is the static busybox
@'
services:
  app:
    entrypoint: /bin/busybox
'@ | Set-Content build.yml

loader build rootfs build.yml -o app.tar
```

O comando imprime uma linha como `[loader] image app.tar: <n> entries`. Execute-a:

```powershell
@'
services:
  app:
    image: app.tar
'@ | Set-Content run.yml

loader run app.tar -f run.yml sh -c "echo hello; exit 3"
```

O código de saída do convidado vira o código de saída do `loader` (aqui, 3).

## 3. Construir a partir de um Dockerfile

Um Dockerfile pode começar com `FROM scratch`:

```dockerfile
FROM scratch
COPY busybox /bin/busybox
ENTRYPOINT ["/bin/busybox"]
```

Construa-o, dando-lhe um nome no store local, e execute-o como um contêiner Docker:

```powershell
loader build -t bb .\context
loader run --name a -e X=42 bb sh -c 'echo v=$X; exit 3'
loader ps -a
loader logs a
loader inspect -f "{{.State.ExitCode}}" a
loader wait a
loader rm a
```

O `run` e o `create` baixam uma imagem que falta, como o Docker (`--pull missing` por padrão; também `always` e `never`). As formas com `-f compose.yml` também baixam a imagem que falta e seguem o `pull_policy` do arquivo.

## 4. Subir um projeto Compose

```powershell
loader compose -f compose.yml -p proj up -d
loader compose -f compose.yml -p proj ps
loader compose -f compose.yml -p proj logs
loader compose -f compose.yml -p proj down
```

Com um serviço chamado `db`, o `ps` lista um contêiner chamado `proj-db-1` com o status `Up`. Serviços na mesma rede do projeto se alcançam pelo nome. Veja [Compose](compose.md) e [Rede](networking.md).

## Próximos passos

- [Como funciona](how-it-works.md) explica o que acontece quando o binário é executado.
- [Isolamento](isolation.md) explica o que um contêiner pode acessar.
- [Configuração](configuration.md) lista todas as variáveis de ambiente.
