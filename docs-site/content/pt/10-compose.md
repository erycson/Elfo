---
title: Compose
section: Guias
---

# Compose

`loader compose` implementa a linha de comando do Docker Compose e o formato de arquivo Compose. Esta página cobre como o Elfo lê arquivos, dá nomes às coisas e o que ele adiciona ou rejeita.

## Uso

```powershell
loader compose [-f FILE]... [-p NAME] [--env-file F] [--profile P] [--project-directory D] [--dry-run] COMMAND
```

Comandos: `up`, `down`, `ps`, `logs`, `exec`, `run`, `config`, `ls`, `start`, `stop`, `restart`, `kill`, `rm`, `pause`, `unpause`, `top`, `port`, `events`, `images`, `cp`, `create`, `wait`, `version`, `build`, `pull`, `push`, `scale`, `watch`, `attach`, `commit`, `export`, `stats`, `volumes`.

Flags globais que recebem um valor: `-f/--file`, `-p/--project-name`, `--env-file`, `--profile`, `--project-directory`, `--ansi`, `--progress`, `--parallel`. Chaves sem valor: `--dry-run`, `--compatibility`, `--all-resources`, `--verbose`, `--no-ansi`. `--parallel`, `--ansi`, `--compatibility` e `--all-resources` são aceitas, mas a saída é texto simples. Uma flag desconhecida falha com `unknown flag: X`.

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
| `cache` | Volume bind em forma longa | Cache write-back; veja [Armazenamento](storage.md#a-extensao-de-cache) |
| `x-elfo-index`, `x-elfo-project` | Serviço (interno) | Índice de rede e projeto, definidos por `run` e pelo Compose |
| `x-elfo-warnings` | Serviço (interno) | Carrega avisos do `run` |

Outras chaves `x-*` são ignoradas.

## Rigor

Uma chave que o Elfo não trata é rejeitada com um erro. Ela nunca é ignorada silenciosamente. O `version` de nível superior é ignorado. Qualquer outra chave de nível superior desconhecida é um erro, e `models` e `provider` não são suportados.

Chaves válidas, mas sem sentido no Windows, produzem o aviso `` `<key>` has no effect in Elfo (<reason>) ``:

| Motivo | Chaves |
| --- | --- |
| Sem dispositivo de terminal | `tty`, `stdin_open` |
| O AppContainer é a fronteira de segurança | `privileged`, `cap_add`, `cap_drop`, `security_opt`, `group_add`, `sysctls` |
| Sem cgroups | `ulimits`, `cpus`, `cpu_shares`, `cpu_period`, `cpu_quota`, `cpu_count`, `cpu_percent`, `cpu_rt_*`, `cpuset`, `memswap_limit`, `mem_reservation`, `mem_swappiness`, `oom_kill_disable`, `oom_score_adj`, `blkio_config`, `shm_size` |
| Sem namespaces nem dispositivos | `ipc`, `pid`, `uts`, `cgroup`, `cgroup_parent`, `userns_mode`, `isolation`, `runtime`, `mac_address`, `gpus`, `devices`, `device_cgroup_rules`, `storage_opt`, `credential_spec`, `use_api_socket` |
| Faz sentido apenas com um registry | `annotations`, `attach` |
| Opções `build.*` | Sem BuildKit |

Outras regras:

- `init: true` avisa que o primeiro processo não é substituído.
- `platform` deve ser `linux/amd64` ou `linux/x86_64`.
- `logging.driver` diferente de `json-file`, `local` ou `none` avisa e volta para `json-file`.
- `working_dir` deve ser absoluto.
- `pids_limit: -1` significa ilimitado; caso contrário, um inteiro positivo.
- `deploy` respeita `replicas`, `resources.limits` (memória e pids; cpus avisa) e `restart_policy`. Chaves exclusivas do Swarm são ignoradas.
- As opções de volume `bind.propagation`, `bind.selinux`, `bind.recursive` e `volume.nocopy` avisam. `bind.create_host_path: false` falha se o caminho não existir.
- `pull_policy` aceita `always`, `never`, `missing`, `if_not_present`, `build`, `daily`, `weekly` e `every_*`.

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
loader compose -f compose.yml -p proj up -d
loader compose -f compose.yml -p proj ps
loader compose -f compose.yml -p proj logs
loader compose -f compose.yml -p proj down
```

Para diferenças em relação ao Docker Compose que não são cobertas aqui, veja [Compatibilidade](compatibility.md).
