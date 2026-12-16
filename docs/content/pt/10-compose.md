---
title: Compose
section: Guias
---

# Compose

`elfo compose` implementa a linha de comando do Docker Compose e o formato de arquivo Compose. Esta página cobre como o Elfo lê arquivos, dá nomes às coisas e o que ele adiciona ou rejeita.

## Uso

```powershell
elfo compose [-f FILE]... [-p NAME] [--env-file F] [--profile P] [--project-directory D] [--dry-run] COMMAND
```

`elfo compose --help` lista os comandos, e `elfo compose COMMAND --help`, as opções de cada um.

Comandos: `up`, `down`, `ps`, `logs`, `exec`, `run`, `config`, `ls`, `start`, `stop`, `restart`, `kill`, `rm`, `pause`, `unpause`, `top`, `port`, `events`, `images`, `cp`, `create`, `wait`, `version`, `build`, `pull`, `push`, `scale`, `watch`, `attach`, `commit`, `export`, `stats`, `volumes`.

Flags globais que recebem um valor: `-f/--file`, `-p/--project-name`, `--env-file`, `--profile`, `--project-directory`, `--ansi`, `--progress`, `--parallel`. Chaves sem valor: `--dry-run`, `--compatibility`, `--all-resources`, `--verbose`, `--no-ansi`. `--ansi` colore o prefixo do serviço em `up` e `logs`, `--compatibility` nomeia os contêineres com `_`, `--parallel` limita quantas imagens são baixadas de uma vez e `--all-resources` inclui redes e volumes sem uso (veja [Contêineres](containers.md)). Uma flag desconhecida falha com `unknown flag: X`.

## Localização de arquivos

Sem `-f`, o Elfo procura na pasta atual e em seus pais por `compose.yaml`, `compose.yml`, `docker-compose.yaml` ou `docker-compose.yml`, além de um arquivo de override (`compose.override.*` ou `docker-compose.override.*`).

| Variável | Significado |
| --- | --- |
| `COMPOSE_FILE` | Lista de arquivos. O separador é `COMPOSE_PATH_SEPARATOR`, padrão `;`. |
| `COMPOSE_ENV_FILES` | Arquivos env |
| `COMPOSE_DISABLE_ENV_FILE` | `1` ou `true` desativa o `.env` padrão |
| `COMPOSE_PROFILES` | Perfis ativos |
| `COMPOSE_PROJECT_NAME` | Nome do projeto |

## Nome do projeto

Em ordem de precedência: `-p`, `COMPOSE_PROJECT_NAME`, o `name:` de nível superior e, por fim, um nome derivado da pasta (em minúsculas, mantendo `a-z`, `0-9`, `-` e `_`, removendo `-` ou `_` iniciais; `elfo` se nada restar). Um nome válido começa com uma letra minúscula ou dígito e contém apenas letras minúsculas, dígitos, `-` e `_`.

Os recursos são nomeados como no Docker: contêineres `<project>-<service>-<n>`, redes `<project>_<name>` (padrão `<project>_default`), volumes `<project>_<name>`. Os rótulos padrão `com.docker.compose.*` são definidos (`project`, `service`, `container-number`, `config-hash`, `oneoff`, `project.working_dir`, `project.config_files`, `version`, `depends_on`). Um serviço cujo hash de configuração mudou é recriado.

## Chaves de extensão do Elfo

| Chave | Onde | Significado |
| --- | --- | --- |
| `cache` | Volume bind em forma longa | Cache write-back; veja [Armazenamento](storage.md#a-extensão-de-cache) |
| `x-elfo-index`, `x-elfo-project` | Serviço (interno) | Índice de rede e projeto, definidos por `run` e pelo Compose |
| `x-elfo-gui` | Serviço | Janelas para programas gráficos; veja [Contêineres](containers.md#programas-gráficos) |
| `x-elfo-warnings` | Serviço (interno) | Carrega avisos do `run` |

Outras chaves `x-*` são ignoradas.

## Rigor

Uma chave que o Elfo não trata é rejeitada com um erro. Ela nunca é ignorada silenciosamente. O `version` de nível superior é ignorado. Qualquer outra chave de nível superior desconhecida é um erro.

A maioria das chaves da especificação do Compose se comporta como no Docker, simulada pelo loader onde o Windows não tem equivalente (veja [Isolamento](isolation.md) e [Contêineres](containers.md)). As que ainda não têm efeito imprimem um aviso (veja também as outras regras abaixo):

| Chave | Motivo |
| --- | --- |
| Um `logging.driver` remoto (`syslog`, `fluentd`, ...) | O `json-file` é usado no lugar |
| `build.ssh`, `build.provenance`, `build.sbom` | Sem repasse de agente SSH nem atestados |

Outras regras:

- `init: true` executa o programa como pid 2 sob o `docker-init`.
- `platform` deve ser `linux/amd64` ou `linux/x86_64`.
- Um `logging.driver` desconhecido é um erro.
- Os `driver_opts` de uma rede de serviço não têm efeito.
- `working_dir` deve ser absoluto.
- `pids_limit: -1` significa ilimitado; caso contrário, um inteiro positivo.
- Como no Compose, `uid`, `gid` e `mode` de secrets e configs valem para os criados de `content` ou `environment`, não para um `file`.
- `deploy` respeita `replicas`, `resources.limits` (memória, pids e cpus) e `restart_policy`. Chaves exclusivas do Swarm são ignoradas.
- As opções de volume `bind.propagation`, `bind.selinux` e `bind.recursive` são aceitas e não mudam nada. Com `volume.nocopy`, um volume vazio não recebe o conteúdo da imagem. `bind.create_host_path: false` falha se o caminho não existir.
- `pull_policy` aceita `always`, `never`, `missing`, `if_not_present`, `build`, `daily`, `weekly` e `every_*`.

## Serviços provider e modelos

Um serviço com `provider` não roda contêiner: `up` e `create` chamam o plugin do Docker `docker-<type>` (ou um programa `<type>` no `PATH`) como `compose --project-name=<nome> up --chave=valor <serviço>`, e `down` chama o `down` dele. As variáveis que ele responde com `setenv` chegam aos serviços que dependem dele como `<SERVIÇO>_<NOME>`, e as de `rawsetenv` com o próprio nome.

Os `models` de nível superior usam o Docker Model Runner (o plugin `docker model`): o modelo é baixado e configurado (`context_size`, `runtime_flags`), e cada serviço que o lista recebe `<MODELO>_MODEL` e `<MODELO>_URL` (ou `model_var` e `endpoint_var`). A URL é a que `docker model status --json` informa; um contêiner ainda não alcança programas escutando no host Windows, então um runner lá não pode ser chamado de dentro dele.

## depends_on e hooks

`depends_on` suporta `service_started`, `service_healthy` e `service_completed_successfully`, além de `required`. Ciclos e serviços indefinidos ou desativados são erros. Os hooks `post_start` e `pre_stop` são suportados.

## Perfis

Um serviço com `profiles` só executa quando um perfil está ativo: por meio de `--profile`, de `COMPOSE_PROFILES` ou nomeando o serviço na linha de comando.

## develop.watch

`compose watch`, ou `up --watch` (`-w`), observa os caminhos em `develop.watch` de cada serviço e aplica a ação da regra.

| Chave | Significado |
| --- | --- |
| `action` | `sync`, `rebuild`, `restart`, `sync+restart` ou `sync+exec` |
| `path` | Caminho observado |
| `target` | Caminho absoluto no contêiner. Obrigatório para as ações `sync`. |
| `ignore`, `include` | Globs relativos ao caminho observado |
| `initial_sync` | Sincroniza uma vez no início |
| `exec` | Comando, obrigatório para `sync+exec` |

O observador consulta a cada 500 ms, comparando horário de modificação e tamanho, e não segue links simbólicos. Se nenhum serviço selecionado tem regras `develop.watch`, o `watch` falha com "none of the selected services is configured for watch (develop.watch)". Ao iniciar, imprime "watch enabled".

## Sessão de exemplo

```powershell
elfo compose -f compose.yml -p proj up -d
elfo compose -f compose.yml -p proj ps
elfo compose -f compose.yml -p proj logs
elfo compose -f compose.yml -p proj down
```

Para diferenças em relação ao Docker Compose que não são cobertas aqui, veja [Compatibilidade](compatibility.md).
