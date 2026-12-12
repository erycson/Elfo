---
title: Contêineres
section: Guias
---

# Contêineres

Esta página cobre as partes do ciclo de vida do contêiner em que o Elfo difere do Docker. Os nomes dos comandos e a maioria das flags coincidem com os do Docker, então apenas as diferenças são listadas.

## Registros e o registry

O Elfo não tem daemon. O estado vive em arquivos em `ELFO_HOME`:

- `containers\<name>\spec` e `state` são arquivos `key=value`. O `state` guarda `id`, `image`, `created`, `started`, `finished`, `exit` e `command`. O `spec` guarda `file`, `service`, `project`, `rm`, `networks` e `index`. A saída do contêiner fica em `containers\<name>\log`.
- Um contêiner em execução é registrado em `run\<pid>`, onde o pid é o processo mais externo do contêiner. O arquivo carrega o nome, o sinal de parada, o período de tolerância, as marcas de parado e pausado, a pasta de controle, o processo filho e os campos de saúde.
- Um mutex de abrangência da máquina, `Local\elfo-registry-lock`, protege as atualizações do registro.
- Se um processo registrado não existe mais, seu registro é encerrado com o código de saída 137.

## Nomes e ids

- Um id tem 12 dígitos hexadecimais: um hash FNV do nome e da hora.
- Sem `--name`, o Elfo gera um nome `adjective_noun`, como `brave_elf`.
- Um nome não pode ser vazio nem conter `/`, `\` ou `:`. Um nome em uso é um erro.
- Os comandos que recebem um contêiner aceitam o nome, o id, um prefixo único de id ou o pid de um contêiner em execução.

## Início

`loader run IMAGE [args]` com opções do Docker (o primeiro argumento começa com `-` e não é `-f`) cria o registro e um arquivo Compose de um serviço (`compose.json`, nome de serviço `app`), e então o executa.

- Em primeiro plano, a saída vai para o terminal e também é anexada ao log do contêiner.
- Com `-d`, e com `start`, o Elfo inicia `loader run -f <compose.json>` como um processo desanexado (novo grupo de processos, oculto quando possível), com stdout e stderr anexados ao log. O log continua acumulando ao longo dos reinícios.
- `--rm` remove o contêiner quando ele termina.

Toda flag do Docker é mapeada, aceita sem efeito ou um erro:

- Mapeadas para chaves do Compose: `-d`, `--name`, `-e/--env`, `--env-file`, `-p/--publish`, `--expose`, `-v/--volume`, `--mount`, `--tmpfs`, `--network/--net`, `--network-alias`, `-h/--hostname`, `--domainname`, `-u/--user`, `-w/--workdir`, `--entrypoint`, `--restart`, `--health-*`, `--no-healthcheck`, `-m/--memory`, `--pids-limit`, `--add-host`, `--dns*`, `-l/--label`, `--label-file`, `--stop-signal`, `--stop-timeout`, `--read-only`, `--privileged`, `--init`.
- Aceitas com um aviso de que não têm efeito: flags que dependem de namespaces de kernel, cgroups ou dispositivos, por exemplo `--cpu-shares`, `--cpuset-cpus`, `--memory-swap`, `--device`, `--ipc`, `--pid`, `--uts`, `--cgroup-parent`, `--gpus`, `--mac-address`, `--platform`, `--ip`.
- Aceitas silenciosamente: `-i`, `-t`, `--sig-proxy`, `--oom-kill-disable`, `--disable-content-trust` e algumas que recebem um valor e são ignoradas, como `--pull`, `--log-driver`, `--log-opt`, `--cidfile`.
- Uma flag desconhecida interrompe com `unknown option: X (see `loader run --help`)`.

`-P` avisa que as portas da imagem não são publicadas automaticamente. `--network` aceita `none`, `host`, `bridge` e `default`, ou o nome de uma rede de usuário existente.

`-p` aceita `[ip:]host:container[/tcp|udp]`; TCP e UDP são tabelas separadas, e o `ip` limita o endereço em que a porta do host escuta.

## Parada

`stop` grava uma marca `stopped` no registro e um arquivo de controle `elfo-ctl-<id>` contendo o número do sinal na pasta de controle do contêiner. Uma thread de controle no contêiner consulta essa pasta a cada 250 ms, pega o arquivo e envia o sinal a todos os processos do contêiner, com o primeiro processo (init) por último. O sinal é 15 por padrão, ou o `stop_signal` do contêiner. Após o período de tolerância, 10 s por padrão ou o valor de `stop_grace`, a árvore de processos é encerrada.

| Comando | Observações |
| --- | --- |
| `stop -t N -s SIG` | Período de tolerância e sinal |
| `kill [-s SIG]` | O sinal padrão é 9. `SIGKILL` encerra o contêiner imediatamente e o marca como parado. Outros sinais vão para o primeiro processo sem período de tolerância. |
| `restart` | `stop` seguido de `start` |
| `rm [-f] [-v] [-l]` | Um contêiner em execução exige `-f`, que o para com período de tolerância 0 |
| `pause` / `unpause` | Suspendem e retomam toda a árvore de processos |
| `rename` | Não permitido em um contêiner em execução |
| `wait` | Consulta a cada 100 ms e imprime o código de saída |
| `logs` | `-f`, `--tail/-n`, `-t`, `--since`, `--until`, `--details`. Com `-t`, o timestamp é o horário da impressão, não o da gravação. |
| `update` | Apenas `--restart`, `-m/--memory`, `--pids-limit` e `--cpus`, aplicados na próxima inicialização. Um contêiner vindo de um arquivo Compose falha com "belongs to a Compose file: edit the file instead". |

## O canal de controle

`exec` exige um contêiner em execução; `cp`, `diff`, `export` e `commit` funcionam também em um parado, sobre a camada salva (veja abaixo).

1. O cliente grava `elfo-op-<id>-<n>.req`, uma requisição JSON.
2. A thread de controle do contêiner a renomeia para `.run` e inicia uma thread de requisição.
3. A thread grava o resultado nos arquivos `.out` e `.err` e, por fim, `.exit`.

Os tipos de requisição são `exec`, `cp-out`, `cp-in`, `diff` e `dump`. O contêiner lembra seu ambiente, diretório de trabalho e usuário e os aplica aos processos iniciados por `exec`.

Diferenças em relação ao Docker:

- `top` e `attach` exigem um contêiner em execução, como no Docker. A camada gravável fica no registro do contêiner (`layer.tar` e `layer.changes`): é salva quando o contêiner termina, a cada poucos segundos enquanto roda e antes de `stop` ou `kill` o encerrar à força.
- `exec -i` e `exec -t` funcionam como no Docker: `-i` transmite a stdin enquanto o comando roda, `-t` dá ao comando um terminal simulado (com `-it` a entrada precisa ser um console, senão: `the input device is not a TTY`).
- Volumes anônimos desaparecem junto com o contêiner.

## Comandos relacionados

`ps`, `inspect`, `top`, `stats`, `port`, `events`, `volume`, `network`, `system`, `version`, `info`, `images`, `tag`, `rmi`, `save`, `import`, `history`, `commit`, `login`, `logout`, `push`, `search`, `prune`, `image prune`, `builder prune` e `create` estão todos implementados. `--format` aceita um subconjunto de templates Go (caminhos de campo, `json`, `index`, `join`, `len`, `lower`, `upper`, `title`, `split`, comparações, `if`, `range`, `with` e o prefixo `table`).

`loader version` e `loader info` reportam a plataforma como `linux/amd64`, o storage driver como `elfo-ram` e o isolamento como `appcontainer`.
