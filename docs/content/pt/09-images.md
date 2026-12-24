---
title: Imagens
section: Guias
---

# Imagens

Uma imagem do Elfo é um tar OCI ou `docker save`. Esta página cobre como construir, armazenar, mover e executar imagens.

## O store

As imagens ficam em `ELFO_HOME\images` como `<name:tag>.tar`. Nomes sem tag recebem `:latest`. Cada tar tem um arquivo `.name` e um arquivo `.meta` que guarda em cache o ID e o tamanho da imagem, para que a listagem seja rápida. Executar uma imagem também cria `<name:tag>.flat`, uma cópia com as camadas descompactadas, que os contêineres mapeiam.

## Construir a partir de um sistema de arquivos raiz

```powershell
elfo build <rootfs> <compose.yml> -o <image.tar>
```

Esta forma é usada quando há exatamente dois argumentos soltos. A pasta se torna o sistema de arquivos da imagem. O arquivo Compose fornece o entrypoint ou o comando (um dos dois é obrigatório). O comando imprime `[loader] image <output>: <n> entries`.

## Construir a partir de um Dockerfile

```powershell
elfo build [OPTIONS] <context>
```

O Dockerfile é `Dockerfile` ou `dockerfile` no contexto; `-f -` o lê da stdin. Sem `-t` nem `-o`, a imagem fica sem nome (`<none>`), como no Docker. Um build bem-sucedido imprime `writing image sha256:<id>` e `naming to <name>`.

Contextos: uma pasta, um arquivo tar, `-` (um tar na stdin), um tarball http(s) ou uma URL git (exige o `git` no `PATH`; `#ref:subdir` é suportado).

### Opções

| Opção | Significado |
| --- | --- |
| `-t, --tag` | Dá um nome à imagem |
| `-f, --file` | Caminho do Dockerfile |
| `-o, --output` | `type=local` (também uma pasta sozinha: os arquivos), `type=tar` (os arquivos num tar; `-` é a stdout), `type=oci` e `type=docker` com `dest=` (a imagem num tar), `type=image` e `type=registry` (`name=`, `push=true`), `type=cacheonly` |
| `--target` | Estágio de build em que parar |
| `--build-arg` | Argumento de build. Um valor vazio lê o ambiente do host. |
| `--label` | Adiciona um rótulo |
| `--platform` | Apenas variantes `linux/amd64` são aceitas; as demais são um erro |
| `--secret` | `id=`, `src=` ou `source=`, `env=` |
| `--ssh id[=pipe\|chave,...]` | O agente SSH de `RUN --mount=type=ssh`: o named pipe dele; sem isso, `SSH_AUTH_SOCK` ou o agente OpenSSH do Windows. Arquivos de chave (RSA, ECDSA ou Ed25519, sem senha, como no Docker) são servidos por um agente do próprio build |
| `--build-context name=value` | Um contexto nomeado: uma pasta, um repositório git ou URL de tarball, `docker-image://ref` ou `oci-layout://pasta[:tag][@digest]` |
| `--allow` | `security.insecure` (`RUN --security=insecure` roda privilegiado), `device` (`RUN --device`, veja [Dispositivos CDI](08-containers.md#dispositivos-cdi)) e `network.host` |
| `--iidfile` | Grava o ID da imagem em um arquivo |
| `--no-cache`, `--no-cache-filter estágio` | Executam de novo todos os `RUN`, ou os dos estágios citados |
| `--check`, `--call=check\|outline\|targets` | As verificações de build do BuildKit (mesmos nomes de regra e `# check=skip=...;error=true`), os argumentos, segredos e agentes do alvo, ou os estágios, sem construir; um build lista os avisos no fim |
| `--cache-from`, `--cache-to` | `type=registry` (`ref=`), `type=local` (`src=`, `dest=`, um OCI image layout), `type=s3` (`bucket=`, `region=`, `endpoint_url=`), `type=azblob` (`account_url=`, `secret_access_key=`), `type=gha` (dentro do GitHub Actions), `type=inline` (também `--build-arg BUILDKIT_INLINE_CACHE=1`); `mode=max`, `tag=`, `ignore-error=true` |
| `--provenance`, `--sbom`, `--attest` | Atestados no índice da imagem, como o BuildKit faz: proveniência SLSA (`mode=min` por padrão em imagem guardada ou enviada, `mode=max`, `version=v0.2`) e o SBOM de uma imagem de scanner (`docker/buildkit-syft-scanner`, ou `generator=`); uma saída `local` recebe `provenance.json` e `sbom.spdx.json` |
| `--network`, `--add-host`, `--shm-size`, `--ulimit` | Valem para cada `RUN`; `RUN --network=none` também |
| `--pull`, `-q`, `--push`, `--progress` | Como no Docker |

As opções de memória e CPU (`-m`, `--cpu-*`, `--cpuset-*`) são ignoradas em silêncio, como o BuildKit faz, assim como `--cgroup-parent`, `--isolation`, `--security-opt`, `--squash`, `--compress` e `--builder`.

### Cache de build

O que cada `RUN`, `COPY`, `ADD`, `WORKDIR` e `VOLUME` altera é guardado em `ELFO_HOME\buildcache` e reaproveitado enquanto tudo o que veio antes for igual: a imagem base, as instruções, o conteúdo dos arquivos copiados, os argumentos de build e as opções de `run`; um passo reaproveitado aparece como `CACHED`. Os segredos não entram, como no Docker. A imagem tem a idade do último passo executado: um build que vem inteiro do cache dá a mesma imagem, e `--no-cache` dá uma mais nova. `builder prune` (`--filter until=24h`, `--filter id=`, `--filter type=`, `--keep-storage 1GB`) e `system prune` o removem, e `system df` mostra o tamanho.

O mesmo cache viaja com `--cache-to` e `--cache-from`: para um registry, para uma pasta, para S3 ou Azure Blob, ou dentro da imagem (`inline`). Como no Docker, `mode=min` (o padrão) leva os passos cuja camada está na imagem e `mode=max` leva todos. O formato e as chaves são os do próprio BuildKit, então o cache gravado por um é usado pelo outro. Para isso, um build com um desses caches monta os passos com o frontend de Dockerfile `docker/dockerfile:1.29.0`, baixado uma vez, como com uma linha `# syntax=`. `ELFO_CACHE_FRONTEND` indica outro, e `off` mantém o construtor do Elfo e um formato de cache próprio, o que também acontece quando a imagem não pode ser baixada. Um passo cuja chave não pode ser derivada com exatidão é executado de novo e não é exportado (ver [compatibilidade](13-compatibility.md)).

### Instruções suportadas

`FROM` (com estágios e `--platform`), `ARG`, `ENV`, `WORKDIR`, `USER`, `CMD`, `ENTRYPOINT`, `SHELL`, `RUN` (incluindo `--mount` para secrets e heredocs), `COPY` e `ADD` (com `--chown`, `--chmod`, `--link`, `--exclude`, `--parents`; `ADD` aceita URLs e fontes git), `HEALTHCHECK`, `EXPOSE`, `LABEL`, `VOLUME`, `STOPSIGNAL`, `MAINTAINER` e `ONBUILD`.

Uma instrução desconhecida interrompe o build com `unknown instruction: X`. `FROM scratch` funciona, e as outras imagens base são obtidas do store ou baixadas.

`RUN` executa `elfo run <image>` para o estágio atual com `ELFO_SANDBOX=0`, porque o build atua como root. Um passo termina com o seu primeiro processo, como no Docker: o que ele deixou em segundo plano é morto, e um passo cujo processo morre faz o build falhar com o código de saída.

!!! note "Camadas"
    Cada instrução que altera o sistema de arquivos gera uma camada, como no Docker. Só os estágios que o alvo precisa são construídos. O `RUN --mount` aceita os tipos `bind`, `cache` (mantido entre builds, com `sharing`), `secret` (também `env=`, `required`, `mode`, `uid`, `gid`), `ssh` (também `required`, `mode`, `uid`, `gid`) e `tmpfs`.

    Uma linha `# syntax=` (ou o argumento de build `BUILDKIT_SYNTAX`) com outro frontend funciona como no BuildKit: a imagem roda como contêiner, chama a API de gateway (`moby.buildkit.v1.frontend.LLBBridge`) pela entrada e saída padrão, e o que ela pede em LLB é resolvido aqui: imagens, pastas do cliente, fontes git e HTTP, comandos com seus mounts, ações de arquivo, merges, diffs, definições aninhadas e os contêineres que ela inicia para rodar processos (`NewContainer`, `ExecProcess`, com segredos em variáveis, terminais e o redimensionamento deles). Isso inclui o frontend de Dockerfile do Docker (`# syntax=docker/dockerfile:1`, `:1-labs`): a imagem é baixada uma vez e roda; um Dockerfile sem essa linha é construído pelo construtor do Elfo.

### .dockerignore

O `.dockerignore` é suportado, incluindo negações e `**`. Um `COPY` cuja origem é ignorada falha com um erro que diz que ela é ignorada pelo `.dockerignore`.

## Executar uma imagem

```powershell
elfo run <image> [-f compose.yml] [args...]
elfo run -f compose.yml [args...]
```

Um caminho de arquivo existente é usado como está; caso contrário, o nome é procurado no store. O `run` e o `create` baixam uma imagem que falta (`--pull missing` por padrão); com `-f`, vale o `pull_policy` do arquivo Compose. Se a imagem não define nem `Entrypoint` nem `Cmd` e você não passa argumentos, o comando falha.

O `run` lê imagens OCI e `docker save` com várias camadas (incluindo as distroless), aplica whiteouts `.wh.*` e descomprime camadas gzip e zstd.

### Configuração efetiva

O Elfo lê apenas estes campos da configuração da imagem: `Entrypoint`, `Cmd`, `Env`, `WorkingDir`, `User`, `Healthcheck`, `Volumes`, `StopSignal` e `ExposedPorts` (usado pelo `-P`). Os limites vêm do Compose ou das flags do `run`.

O Compose prevalece sobre a imagem:

- Se o Compose define um `entrypoint`, o `Cmd` da imagem é descartado.
- Se o Compose não define nenhum dos dois, os valores da imagem são usados.
- O ambiente começa com as variáveis da imagem, e os valores do Compose as substituem.

Os avisos encontrados ao montar o manifesto são impressos como `[loader] warning: ...`.

## Mover imagens

| Comando | Comportamento |
| --- | --- |
| `pull NAME[:TAG\|@DIGEST]` | Baixa pelo WinHTTP do Windows (TLS e proxy vêm do Windows). Escolhe o manifesto `linux/amd64` de um índice, verifica o SHA-256 de cada blob e imprime a saída do Docker, terminando com as linhas `Digest:` e `Status:`. Com `-q`, imprime só a referência. |
| `push NAME[:TAG]` | Envia para um registry. `-a` envia todas as tags de um repositório. |
| `load [-i arquivo] [-t nome] [-q]` | Carrega um tar. Os nomes vêm de `RepoTags` ou da anotação OCI `ref.name`, ou de `-t`; uma imagem sem nenhum fica sem tag e imprime `Loaded image ID: sha256:<id>`. |
| `save`, `import`, `tag`, `rmi`, `history`, `commit`, `images`, `image inspect`, `image prune` | Como no Docker; o `save` grava o arquivo do Docker 25 (um layout de imagem OCI com `manifest.json`) |
| `login`, `logout` | As credenciais são armazenadas em `ELFO_HOME\auth.json` (`auths` em base64). Os aliases do Docker Hub mapeiam para `registry-1.docker.io`. |
| `search` | Consulta o Docker Hub. `ELFO_HUB` substitui a URL base (usado pelos testes). |

Uma imagem sem nome (`<none>`) é deixada por um `build`, `load`, `import` ou `commit` sem nome, e por um nome que passa para outra imagem; `images -f dangling=true` as lista, elas rodam e são removidas pelo ID, e `image prune` apaga as que nenhum contêiner usa (`-a`: toda imagem que nenhum contêiner usa).

`builder prune` remove o [cache de build](#cache-de-build).
