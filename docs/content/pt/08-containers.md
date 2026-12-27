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

`elfo run IMAGE [args]` com opções do Docker (o primeiro argumento começa com `-` e não é `-f`) cria o registro e um arquivo Compose de um serviço (`compose.json`, nome de serviço `app`), e então o executa.

- Em primeiro plano, a saída vai para o terminal e também é anexada ao log do contêiner.
- Um `run` em primeiro plano é um cliente do contêiner: `ctrl-p,ctrl-q` (ou `--detach-keys`) sai dele no `run -it`, e quando o cliente some o contêiner continua. Sem `-i` o programa não recebe entrada. Com uma política de reinício o `run` termina com a primeira execução do programa.
- `run` termina com o status do programa. Quando é recusado ou o contêiner não consegue iniciar, termina com 125, com 126 se o programa não pode ser executado e com 127 se o programa não é encontrado. Um `create` com opções sem sentido termina com 125.
- As opções curtas podem ser juntadas em qualquer ordem (`-di`, `-itv /a:/b`).
- Com `-d`, e com `start`, o Elfo inicia `elfo run -f <compose.json>` como um processo desanexado (novo grupo de processos, oculto quando possível), com stdout e stderr anexados ao log. O log continua acumulando ao longo dos reinícios.
- `--rm` remove o contêiner quando ele termina; quando o `run` retorna, o registro já não existe e o nome está livre. É recusado junto com uma política de reinício, como no Docker.
- Quando o primeiro processo de um contêiner termina, o que ele deixou rodando no contêiner é morto na hora, como o Linux faz com um namespace de PID (também com `ELFO_SANDBOX=0`).

Toda flag do Docker é mapeada, aceita sem efeito ou um erro:

- Mapeadas para chaves do Compose: `-d`, `--name`, `-e/--env`, `--env-file`, `-p/--publish`, `--expose`, `-v/--volume`, `--mount`, `--tmpfs`, `--network/--net`, `--network-alias`, `-h/--hostname`, `--domainname`, `-u/--user`, `-w/--workdir`, `--entrypoint`, `--restart`, `--health-*`, `--no-healthcheck`, `-m/--memory`, `--pids-limit`, `--add-host`, `--dns*`, `-l/--label`, `--label-file`, `--stop-signal`, `--stop-timeout`, `--read-only`, `--privileged`, `--init`, `--gui`.
- Implementadas ou validadas como no Docker (veja "Opções de segurança, namespaces e dispositivos" abaixo): `--cap-add/--cap-drop`, `--security-opt`, `--group-add`, `--sysctl`, `--init`, `--ip/--ip6/--link-local-ip/--mac-address`, `--ipc`, `--pid`, `--uts`, `--userns`, `--cgroupns`, `--cgroup-parent`, `--runtime`, `--isolation`, `--device`, `--device-cgroup-rule`, `--gpus`, `--storage-opt`, `--annotation`, `--volume-driver`, `--platform`, `--sig-proxy`, `--detach-keys`.
- Aceitas sem efeito: `--disable-content-trust`; o valor de `-a`/`--attach` é ignorado. `--pull` (`missing` por padrão, `always`, `never`) decide se a imagem é baixada antes, `--cidfile` grava o id do contêiner em um arquivo, e `--log-driver` e `--log-opt` são mapeadas para `logging` (`max-size`, `max-file`; `none` não guarda log).
- Uma flag desconhecida interrompe com `unknown option: X (see `elfo run --help`)`.

`-P` publica as portas expostas da imagem em portas livres do host. `--network` aceita `none`, `host`, `bridge`, `default` e `container:<nome ou id>` (a rede de outro contêiner), ou o nome de uma rede de usuário existente.

`-p` aceita `[ip:]host:container[/tcp|udp]`; TCP e UDP são tabelas separadas, e o `ip` limita o endereço em que a porta do host escuta.

## Parada

`stop` grava uma marca `stopped` no registro e um arquivo de controle `elfo-ctl-<id>` com um número de sinal por linha na pasta de controle do contêiner, de modo que sinais enviados em sequência (`kill`, `stop`) chegam todos, em ordem. Uma thread de controle no contêiner acorda quando a pasta muda (e olha pelo menos a cada 250 ms), pega o arquivo e envia o sinal somente ao primeiro processo (pid 1), como o Docker. O sinal é 15 por padrão, ou o `stop_signal` do contêiner. Após o período de tolerância, 10 s por padrão ou o valor de `stop_grace`, a árvore de processos é encerrada.

O pid 1 é o init do namespace de PIDs do contêiner e é tratado como no Linux (`pid_namespaces(7)`): um sinal para o qual ele não tem tratador não faz nada, venha do próprio contêiner (`raise`, `kill 1`, também por `exec`) ou de `kill -s` e `stop`. `SIGKILL` e `SIGSTOP` só funcionam de fora do contêiner (`elfo kill`, `elfo stop`, o encerrador por falta de memória); enviados de dentro são descartados e o `kill` ainda retorna 0. `kill -1` nunca atinge o pid 1. Uma falha do pid 1 (um `SIGSEGV` real, `abort`) continua a encerrá-lo. Por isso, um programa sem tratador de `SIGTERM` faz o `stop` esperar o período de tolerância e terminar com 137; o `--init` evita isso. Um programa executado diretamente (`elfo ./prog`) também é o pid 1, mas Ctrl+C e o fechamento do terminal continuam a encerrá-lo.

Um processo cujo pai terminou passa a ser filho do pid 1 (ou do `PR_SET_CHILD_SUBREAPER` mais próximo acima dele), como no Linux: o pid 1 recebe `SIGCHLD` quando ele termina e o recolhe com `wait`, também quando já havia terminado ou foi iniciado por `exec`. Um programa que nunca espera deixa zumbis; com `--init`, o `docker-init` os recolhe.

| Comando | Observações |
| --- | --- |
| `stop -t N -s SIG` | Período de tolerância e sinal |
| `kill [-s SIG]` | O sinal padrão é 9. `SIGKILL` encerra o contêiner imediatamente e o marca como parado. Outros sinais vão para o primeiro processo sem período de tolerância. |
| `restart` | `stop` seguido de `start`; um contêiner `--rm` fica, com os seus arquivos, e sai quando termina por si |
| `rm [-f] [-v] [-l]` | Um contêiner em execução exige `-f`, que o para com período de tolerância 0 |
| `pause` / `unpause` | Param e retomam todas as threads do programa. Um contêiner pausado continua respondendo a leituras do seu `/proc`, a `top` e `cp`; `exec`, `attach` e `start` são recusados, nenhum teste de saúde roda, e `stop` o despausa para entregar o sinal. `kill` também, a não ser que o contêiner tenha um sinal de parada próprio (`--stop-signal`, `STOPSIGNAL`) e este seja outro: esse sinal espera o `unpause` |
| `rename` | Também um contêiner em execução; os outros o encontram pelo nome novo |
| `wait` | Consulta a cada 100 ms e imprime o código de saída |
| `logs` | `-f`, `--tail/-n`, `-t`, `--since`, `--until`. O Elfo registra quando cada linha é gravada, e `-t` e os filtros de tempo usam esse horário. O que o contêiner escreveu na saída de erro sai na saída de erro. `--details` é aceita e não tem efeito. |
| `update` | `--restart`, `-m`, `--memory-swap`, `--memory-reservation`, `--kernel-memory`, `--pids-limit`, `--cpus`, `-c`, `--cpu-period`, `--cpu-quota`, `--cpu-rt-*`, `--cpuset-*`, `--blkio-weight`. Um contêiner em execução recebe os novos limites na hora. Isso também vale para contêineres criados pelo Compose. |

## O canal de controle

`exec` exige um contêiner em execução; `cp`, `diff`, `export` e `commit` funcionam também em um parado, sobre a camada salva (veja abaixo).

1. O cliente grava `elfo-op-<id>-<n>.req`, uma requisição JSON.
2. A thread de controle do contêiner a renomeia para `.run` e inicia uma thread de requisição.
3. A thread grava o resultado nos arquivos `.out` e `.err` e, por fim, `.exit`.

Os tipos de requisição são `exec`, `cp-out`, `cp-in`, `diff` e `dump`. O contêiner lembra seu ambiente, diretório de trabalho e usuário e os aplica aos processos iniciados por `exec`.

Diferenças em relação ao Docker:

- `top` e `attach` exigem um contêiner em execução, como no Docker. `top` mostra as linhas de comando dos programas, conforme as opções de `ps` recebidas (`-ef` por padrão; também `aux` e `-o`, `-eo` com uma lista de colunas). Os PIDs são os do contêiner, como o `ps` dentro dele mostra (o primeiro processo é 1), e não os da máquina, como no Docker: aqui esses são os do Windows, que nada dizem ao programa. O `inspect` tem em `State.Pid` o PID do Windows do processo que roda o primeiro programa do contêiner, como no Docker, e 0 quando não há nenhum (terminou, ou está entre duas execuções de uma política de reinício). Quem encerra esse processo à força encerra o contêiner com 137, como faz no Docker um `SIGKILL` vindo de fora (`OOMKilled` continua `false`): uma política de reinício conta isso como falha, e o que ele gravou é mantido como descrito abaixo. Um usuário que não seja root aparece pelo número. A camada gravável fica no registro do contêiner (`layer.tar` e `layer.changes`): é salva quando o contêiner termina, a cada poucos segundos enquanto roda e antes de `stop` ou `kill` o encerrar à força. Um loader encerrado à força (Gerenciador de Tarefas, uma falha) não perde nada: o lançador acima dele, que segura com ele os arquivos na memória, grava a camada. Se o lançador também for encerrado, fica o que foi salvo por último, então as escritas dos últimos segundos se perdem. Fora do AppContainer os arquivos sendo salvos ficam em `ELFO_HOME\layers`, e cada início remove os das execuções encerradas. Os que versões anteriores deixaram em `%TEMP%` só são removidos se nenhum processo tiver o número do nome, se forem mais antigos que a última inicialização da máquina ou que 24 horas, e se nem esta pasta, nem a padrão, nem uma que uma execução no AppContainer indique tiver a execução no registro.
- `exec -i` e `exec -t` funcionam como no Docker: `-i` transmite a stdin enquanto o comando roda, `-t` dá ao comando um terminal simulado (com `-it` a entrada precisa ser um console, senão: `the input device is not a TTY`).
- O terminal do `-t` (`run`, `exec`, `start -ai`, Compose e a API) é um só objeto do contêiner, partilhado por seus processos. Os ajustes (`stty`), o tamanho, a sessão e o grupo em primeiro plano são do terminal: um filho lê as teclas, e um editor devolve ao shell os ajustes que ele tinha. `^C`, `^\` e `^Z` vão ao grupo em primeiro plano mesmo quando ninguém está lendo, um processo em segundo plano que lê para com `SIGTTIN`, e um novo tamanho de janela chega como `SIGWINCH`. O lançador do contêiner segura o terminal, e `run -it`, `start -ai` e `attach` são clientes dele: `ctrl-p,ctrl-q` (ou `--detach-keys`) deixa o contêiner rodando, e fechar a janela também, a não ser que o primeiro processo termine com o `SIGHUP` que o `run` repassa, como no Docker. O `--rm` continua removendo o contêiner quando ele termina.
- `attach` passa a entrada a um contêiner criado com `-i` (com `--no-stdin`, não), põe o console em modo bruto quando há terminal, e sai com o status do contêiner, ou 0 quando as teclas o desanexam. Quando a entrada de um cliente acaba, a de um contêiner sem terminal só é fechada se ele foi criado anexado (`run -i`), e continua aberta com `run -di`. O cliente mostra a saída até o contêiner terminar, também depois que a sua própria entrada acabou. Um `run` em primeiro plano sem `-t` e o `compose run` são clientes do mesmo jeito: outros podem se anexar ao lado deles, e quando o cliente some o contêiner continua. O mesmo vale com `ELFO_SANDBOX=0` e `1`.
- O `rm` mantém os volumes anônimos; `rm -v` e `--rm` os removem.

## Opções de segurança, namespaces e dispositivos

O Elfo não tem kernel, então cada opção abaixo é simulada dentro do loader e se comporta como a do Docker. Valores inválidos falham com a mensagem do próprio Docker.

| Opção (chave do Compose) | Comportamento |
| --- | --- |
| `--cap-add`, `--cap-drop`, `--privileged` (`cap_add`, `cap_drop`, `privileged`) | Conjuntos de capacidades reais, a partir do conjunto padrão do Docker. `--cap-drop` é aplicado primeiro e depois `--cap-add`; `ALL` é aceito. `capget`, `capset` e `prctl` funcionam, e `/proc/self/status` mostra `CapInh`, `CapPrm`, `CapEff`, `CapBnd`, `CapAmb`. Sem `DAC_OVERRIDE` (`--cap-drop DAC_OVERRIDE` ou `ALL`), o root obedece às permissões de arquivo como qualquer usuário; com `DAC_READ_SEARCH` ele ainda lê todos os arquivos e pastas. Sem `CHOWN` e `FOWNER` ele só altera o que é dele. Um nome desconhecido falha com `Unknown capability to add/drop: "X"`. |
| `--security-opt` (`security_opt`) | `no-new-privileges` define `NoNewPrivs` em `/proc/self/status`. `seccomp`, `apparmor`, `label`, `systempaths` e `writable-cgroups` são aceitos. Qualquer outro falha com `invalid --security-opt`. |
| `--group-add` (`group_add`) | Nomes são resolvidos em `/etc/group` (erro: `Unable to find group X`); números são usados como estão. Os grupos aparecem em `Groups:` de `/proc/self/status`. |
| `--sysctl` (`sysctls`) | Só as chaves que o Docker permite (`net.*`, `fs.mqueue.*`, `kernel.msg*`, `kernel.sem`, `kernel.shm*`); as outras falham com `sysctl "X" is not whitelisted`. Os valores aparecem em `/proc/sys`. Escrever em `/proc/sys` falha com `EROFS`, a menos que o contêiner seja privilegiado. |
| `--init` (`init`) | O programa roda como pid 2 sob um pid 1 chamado `docker-init`. `/proc/1` existe, o pai do programa é 1 e um sinal para o pid 1 (`kill 1`, `kill -s`, `stop`) é repassado ao programa, que o recebe como qualquer processo. `SIGKILL` e `SIGSTOP` enviados de dentro ao pid 1 não fazem nada. |
| `--ip`, `--ip6`, `--link-local-ip`, `--mac-address` (`ipv4_address`, `ipv6_address`, `link_local_ips`, `mac_address`) | Endereço fixo em uma rede definida pelo usuário (na rede padrão o `run` falha com `user specified IP address is supported on user defined networks only`). Os outros contêineres da rede o alcançam, o contêiner vê `eth0` (`/proc/net`, `/sys/class/net/eth0`) com esse IP e MAC, e o `inspect` os mostra. Sem `--mac-address`, o MAC é `02:42:` mais o IP. |
| `--isolation` (`isolation`) | `default`: AppContainer menos privilegiado (LPAC). `compat`: AppContainer comum (veja [Isolamento](isolation.md)). Os valores do Docker no Windows são recusados, como no Docker em Linux. |
| `--ipc`, `--pid`, `--uts`, `--userns`, `--cgroupns`, `--cgroup-parent`, `--runtime` | Validadas com as mensagens do Docker (`invalid IPC mode`, `invalid PID mode`, `unknown or invalid runtime name`, ...) e mostradas pelo `inspect`. `--uts host` usa o nome da máquina Windows. `pid: host` e `container:x` compartilham o namespace de processos entre contêineres, e os modos de `ipc` `shareable`, `host` e `container:x` compartilham IPC SysV, filas POSIX e `/dev/shm`. Um contêiner iniciado por uma versão do Elfo com outro formato da tabela de processos não participa: `--pid container:x` sobre ele é recusado, e `pid: host` o deixa de fora; reinicie-o. `--ipc container:x` sobre um com outras estruturas na memória também é recusado. |
| `--device`, `--device-cgroup-rule` | Dispositivos que o convidado tem (`/dev/null`, `zero`, `full`, `random`, `urandom`, `tty`, `console`, `ptmx`) são aceitos. `/dev/snd` dá ao contêiner o som do Windows, com o microfone (veja [Som](#som)). `/dev/input` dá os controles de videogame (veja [Programas gráficos](#programas-gráficos)). `/dev/dri` dá a ele a placa de vídeo (veja [Placa de vídeo](#placa-de-vídeo)). Um arquivo ou pasta do Windows é montado no caminho do contêiner. Qualquer outro dispositivo falha com `error gathering device information while adding custom device`. As regras são conferidas no formato do Docker. |
| `--gpus` | Dá ao contêiner a placa de vídeo do Windows (veja [Placa de vídeo](#placa-de-vídeo)). O driver pode ser omitido ou ser `nvidia`; outro driver, ou uma máquina sem Vulkan, falha com o `could not select device driver ... with capabilities: [[gpu]]` do Docker. |
| `--storage-opt` | Falha com o erro que o Docker dá em uma máquina sem esse suporte (`--storage-opt is supported only for overlay over xfs with 'pquota' mount option`). |
| `--annotation`, `--volume-driver`, `--platform` | As anotações são guardadas e mostradas pelo `inspect`. Só existe o driver de volume `local`. A plataforma precisa ser `linux/amd64`. |
| `--sig-proxy` | Os sinais do cliente vão ao primeiro processo do contêiner, e o comando continua esperando: Ctrl+C é `SIGINT`, Ctrl+Break `SIGQUIT`, uma janela fechada `SIGHUP`, como no Linux (a linha de comando do Docker para Windows envia `SIGTERM`), o fim da sessão do Windows `SIGTERM`. O `run` sempre os repassa; `start -a` e `attach`, só a um contêiner sem terminal, pois em um com terminal as teclas vão a ele. Com `--sig-proxy=false` (`run`, `attach`) o Ctrl+C encerra só o cliente, com 130, e o contêiner continua. |
| `use_api_socket` | Entrega ao contêiner o socket da API do Docker (veja [API do Docker](#api-do-docker)). |

### Dispositivos CDI

Como no Docker, `--device fabricante.com/classe=nome` (também em `devices` do Compose e em `RUN --device`) acrescenta o que uma especificação [CDI](https://github.com/cncf-tags/container-device-interface) lista: variáveis de ambiente, montagens, nós de dispositivo, grupos e [hooks](#hooks-de-cdi). As especificações são os arquivos `.json` e `.yaml` de `ELFO_HOME\etc\cdi` e `ELFO_HOME\var\run\cdi` (o segundo prevalece), e `docker info` lista os dispositivos. O `hostPath` de uma montagem é um caminho do Windows; um nó de dispositivo é um que `--device` aceita. Sem especificação, `nvidia.com/gpu` é a placa de `--gpus`. Em um build, um dispositivo exige `--allow device`, a menos que a especificação o anote com `org.mobyproject.buildkit.device.autoallow`, e um que ninguém tem fica de fora, a menos que seja `required`.

#### Hooks de CDI

Os `hooks` de uma especificação rodam nos pontos do ciclo de vida do OCI, como o `runc` os roda para o Docker: `prestart`, `createRuntime`, `createContainer`, `startContainer`, `poststart` e `poststop`, cada um com seus `args`, `env` e `timeout`, e o estado do contêiner em JSON na entrada. A pasta do bundle tem um `config.json` com `root.path`, o processo, o hostname e as anotações. Um hook que falha antes ou logo depois da partida faz a partida falhar com o que o hook escreveu, como em qualquer partida que falha (`run` sai com 125, `start` com 1, e o contêiner fica `Created` com status 128); um `poststop` que falha é só um aviso. O `path` é do host, exceto no `startContainer`, em que é do contêiner; um caminho que começa com `/` fica dentro de `ELFO_HOME`.

- Um programa **Linux** (ELF ou `#!`) roda dentro do contêiner, onde `root.path` é `/`, e por isso altera o rootfs diretamente (como o `nvidia-ctk` faz com links, o cache do linker e permissões).
- Um programa **Windows** roda no host. Como o rootfs vive na memória, ele recebe uma cópia na pasta que `root.path` indica, e o que ele altera ali volta para o contêiner. Sem `env`, herda o do Elfo. Nomes que o Windows recusa usam os mesmos caracteres substitutos do WSL, e os links do rootfs não são copiados.
- O `poststop` vê o rootfs como o contêiner o deixou, em uma cópia dentro do bundle (vazia se o contêiner foi morto antes de ela ser feita).

## Programas gráficos

`run --gui` (chave do Compose `x-elfo-gui: true`) mostra as janelas de programas Linux, Wayland ou X11, como janelas do Windows. Não há VNC, servidor X à parte nem nada para instalar: o contêiner ganha um compositor Wayland e um servidor X11 que fazem parte do Elfo, com `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` e `DISPLAY=:0` já definidos (também no `exec`).

```powershell
elfo run --gui minha-imagem meu-programa
```

- Cada janela do programa, e cada popup, é uma janela do Windows, com a barra de título do Windows. Mouse, roda, teclado (com o layout do Windows, inclusive AltGr), redimensionar (dentro dos tamanhos mínimo e máximo que o programa pede), maximizar e fechar funcionam, assim como o cursor de mouse do próprio programa.
- O texto e as imagens copiados em um programa vão para a área de transferência do Windows (imagens como `image/png`), e o que for copiado no Windows pode ser colado no programa. Como no Linux, um programa só lê ou escreve a área de transferência enquanto uma de suas janelas está com o teclado.
- Os programas arrastam e soltam entre suas janelas como no Linux (XDND e `wl_data_device`), inclusive de um programa Wayland para um programa X11 do mesmo contêiner e vice-versa. Arquivos, pastas e texto arrastados do Windows podem ser soltos em um programa. Os arquivos são copiados para o contêiner, em `/tmp/.elfo-drop`, e o programa recebe os endereços `file://` deles. Um arraste que sai das janelas do programa continua como um arraste do Windows: os arquivos são copiados para `%USERPROFILE%\.elfo\drag` e podem ser soltos na área de trabalho ou em qualquer programa do Windows.
- O compositor roda dentro do sandbox; só os pixels prontos chegam ao processo dono das janelas, por memória compartilhada. Precisa do sandbox (com `ELFO_SANDBOX=0` não há janelas).
- Protocolos: `wl_compositor`, `wl_subcompositor`, `wl_shm`, `wl_seat` (ponteiro e teclado), `wl_output`, `wl_data_device_manager` (área de transferência), `xdg_wm_base`, `xdg-decoration`.
- X11: o protocolo principal (janelas, desenho, pixmaps, eventos, seleções), as extensões XKEYBOARD, XInput2 (com rolagem suave), MIT-SHM, RENDER e BIG-REQUESTS e as tarefas de um gerenciador de janelas, então nenhum outro é necessário (uma imagem pode rodar o seu, veja abaixo). As fontes do núcleo X são desenhadas com a Consolas do Windows. Programas X também têm a área de transferência do Windows.
- Um jogo pode prender o mouse: ponteiro travado ou confinado e movimento relativo (Wayland `zwp_pointer_constraints_v1` e `zwp_relative_pointer_manager_v1`; no X11, grabs e o movimento bruto do XInput 2). O Windows o solta quando você muda para outra janela (Alt+Tab). A tela cheia em resolução menor também funciona (`wp_viewporter`, `xdg_output`).
- Controles de videogame: com `--device /dev/input`, os controles do Windows ficam em `/dev/input` como dispositivos evdev (`event0`..) e joydev (`js0`..). Um que o Windows vê pelo XInput (Xbox e compatíveis) é um controle do Xbox 360, com vibração. O force feedback é o do kernel: vibração, efeitos periódicos e ganho nos controles com dois motores, como o Linux os emula ali, e, nos volantes e joysticks da classe HID PID, todos os efeitos que têm, ganho e autocentralização, como o `hid-pidff` faz; os efeitos acabam quando o programa fecha o dispositivo. Um Switch Pro Controller ou Joy-Con é assumido como o `hid-nintendo` faz, com calibração e HD rumble. Qualquer outro joystick ou gamepad é lido por HID e mantém o nome, os ids, os botões e os eixos, mapeados como o `hid-input` do Linux faz; um DualShock 4 ou DualSense é mapeado como o `hid-playstation`, com vibração. Como fazem esses dois drivers, um controle PlayStation ou Switch tem também um segundo dispositivo com o acelerômetro e o giroscópio, calibrados e com timestamp, e um PlayStation um dispositivo multitouch para o touchpad; as luzes ficam em `/sys/class/leds` (escritas por um contêiner privilegiado, já que o Docker monta `/sys` somente leitura) e a bateria em `/sys/class/power_supply`. Como no Linux, um controle conectado ou desconectado com o contêiner rodando aparece ou some ali, com eventos do inotify, e em `/sys/class/input`; ler um que foi desconectado falha com `ENODEV`. Funciona também sem `--gui`.
- OpenGL (até 4.5) funciona no Wayland, no X11 com GLX e com EGL: o Mesa desenha com o processador dentro do contêiner (instale `mesa-dri-gallium` no Alpine, `libgl1-mesa-dri` no Debian).
- O desenho é feito pelo processador, na memória compartilhada, a não ser que o contêiner tenha a [placa de vídeo](#placa-de-vídeo).
- Testado com o terminal `foot`, o `xterm`, o `xclock` e o `xeyes` do Alpine e com os programas de teste do próprio Elfo (`fixtures/musl/wayland.c` e `x11.c`), e com programas GTK 3, GTK 4, Qt 5 (`keepassxc`, pelo X11) e Qt 6 (`qterminal`), no Wayland e no X11. Com a extensão SHAPE, janelas não retangulares mantêm o formato no Windows (o `xeyes` mostra só os olhos), e onde a janela não recebe o ponteiro o clique vai para o que está embaixo.

### Áreas de trabalho completas

Quando um programa do contêiner vira o gerenciador de janelas do X11, como faz um ambiente de área de trabalho, a tela X inteira aparece como uma única janela do Windows, sem bordas e do tamanho da tela principal, e o gerenciador de janelas do convidado posiciona, decora e dá foco às janelas lá dentro. O XFCE 4 do Alpine roda assim: painel, menus, ícones na área de trabalho, terminal, gerenciador de arquivos, mover, maximizar e fechar janelas.

![XFCE do Alpine rodando num contêiner do Elfo no Windows](../../assets/xfce.jpg)

```dockerfile
FROM alpine:3.22
RUN apk add --no-cache xfce4 xfce4-terminal dbus dbus-x11 font-dejavu adwaita-icon-theme
RUN dbus-uuidgen --ensure=/etc/machine-id
ENV XDG_SESSION_TYPE=x11
CMD ["dbus-launch", "--exit-with-session", "startxfce4"]
```

```powershell
elfo build -t meu-desktop .
```

```powershell
elfo run --gui meu-desktop
```

- `ENV XDG_SESSION_TYPE=x11` avisa ao Elfo que a imagem é uma área de trabalho: os toolkits são apontados para o X11 (`GDK_BACKEND=x11`, `QT_QPA_PLATFORM=xcb`) e `WAYLAND_DISPLAY` não é definido, para nenhum programa abrir janela fora da área de trabalho.
- Teclas como Alt+F4 vão para a área de trabalho. Saia dela com Alt+Tab ou pela barra de tarefas do Windows; fechar a janela "Elfo" pela barra de tarefas encerra a sessão.
- A tela começa com o tamanho do monitor principal e acompanha a resolução dele; o `xrandr` lista os tamanhos comuns, troca para um deles e aceita modos novos. Não há D-Bus de sistema, então o que depende dele, como o gerenciamento de energia, não está presente.

## Placa de vídeo

Com `--gpus all` (no Compose, `gpus` ou uma reserva de dispositivo), `--device /dev/dri`, `-v /dev/dri:/dev/dri` ou `--privileged`, o contêiner usa a placa de vídeo do Windows. Não há nada a instalar no Windows além do driver da própria placa.

```powershell
elfo run --gui --gpus all my-image vkcube
```

- Vulkan: o Elfo coloca no contêiner um driver (`/usr/share/vulkan/icd.d/elfo.json`) que passa cada chamada à Vulkan do Windows. A imagem precisa do carregador Vulkan (`vulkan-loader` no Alpine, `libvulkan1` no Debian). Com `--gui`, os programas apresentam em janelas Wayland e X11.
- OpenGL e OpenGL ES: o Mesa os desenha sobre a Vulkan (Zink). O Elfo define `GALLIUM_DRIVER=zink` quando a imagem tem o carregador Vulkan e nenhuma das variáveis `GALLIUM_DRIVER`, `MESA_LOADER_DRIVER_OVERRIDE` e `LIBGL_ALWAYS_SOFTWARE` está definida. Instale o Mesa como para desenhar sem a placa.
- Cada quadro pronto é copiado de volta para a memória e entregue ao compositor, por isso janelas muito grandes custam mais que no Linux.
- Com uma placa NVIDIA há CUDA, NVML e `nvidia-smi`, como no Docker com o NVIDIA container toolkit. Em uma imagem com glibc (Debian, Ubuntu), em um Windows com o WSL instalado, o contêiner recebe o que o Docker no WSL2 lhe dá: `/dev/dxg`, cujas chamadas o Elfo passa ao kernel gráfico do Windows, e as bibliotecas Linux da NVIDIA e da Microsoft (`libcuda`, `libnvidia-ml`, `libdxcore`, `nvidia-smi`), lidas deste computador quando o contêiner inicia e nunca copiadas. Programas que usam a API do driver, a biblioteca de runtime da NVIDIA (`libcudart`) ou o PyTorch rodam na placa. Como no WSL2, não há nós `/dev/dri` nem `/dev/nvidia*`.
- Em uma imagem sem glibc (Alpine), ou sem o WSL no Windows, a `libcuda.so.1` e a `libnvidia-ml.so.1` do Elfo passam cada chamada à `nvcuda.dll` e à `nvml.dll` do Windows, e o `nvidia-smi` executa o do Windows. Só a API do driver e a NVML funcionam assim: a `libcudart` verifica a integridade do driver, em que uma biblioteca de repasse não passa (`Error 103: integrity checks failed`). Nenhum processo do Windows é listado e as opções que alteram a placa são recusadas com `Insufficient Permissions`.
- Um filho criado por `fork` de um processo que usou a placa não a tem: na CUDA ele recebe `CUDA_ERROR_NOT_INITIALIZED`, como no Linux. Um programa que esse filho execute tem CUDA por `/dev/dxg`, mas não Vulkan: desenha OpenGL com o processador e não vê placa Vulkan (um editor que abre o jogo que executa, por exemplo), e também não alcança a CUDA pelas bibliotecas de repasse. O driver gráfico do Windows fica na memória do processo criado por `fork`, sem suas threads e conexões, e não pode ser iniciado de novo ali.
- Testado com uma NVIDIA RTX 3090 (`nvidia-smi`, `libcudart` 11 e 12, treino com PyTorch 2.15 no Debian, um kernel CUDA e callbacks, `vulkaninfo`, `vkcube` em Wayland, XCB e Xlib, `glxgears` e `es2gears` do Alpine).

## Som

Os programas Linux tocam pelo Windows. O Elfo tem o próprio servidor PulseAudio dentro do contêiner: não há nada para instalar no host, e `PULSE_SERVER` já vem definido.

| Como o contêiner é executado | Reprodução | Microfone |
|---|---|---|
| `run --gui` | Sim | Não |
| `run --device /dev/snd`, `run --privileged` | Sim | Sim |
| `-v /run/user/1000/pulse:/run/user/1000/pulse` (ou o próprio socket), como num host Linux | Sim | Sim |
| Nos demais casos | Não | Não |

```powershell
elfo run --device /dev/snd my-image paplay /sounds/bell.wav
```

- Cada fluxo de um programa é um fluxo do dispositivo padrão do Windows: segue o misturador de volume do Windows e a troca do dispositivo padrão. O `pactl` lista e altera fluxos, volumes e mudo.
- Formatos de amostra de 8 bits a float de 32 bits, A-law e μ-law, qualquer taxa e até 32 canais; o Windows reamostra e redistribui os canais.
- Um programa que fala PulseAudio precisa só da biblioteca cliente (`libpulse`). Um programa que só fala ALSA funciona com `--device /dev/snd` (ou `--privileged`), sem plugin na imagem: o contêiner tem os dispositivos do kernel `controlC0`, `pcmC0D0p` e `pcmC0D0c` de uma placa, `Elfo`, com transferência por `mmap` ou leitura/escrita e `poll`, e as entradas dela em `/sys/class/sound` (e em `/proc/asound` quando privilegiado, porque nos demais casos o Docker o esconde). Ela toca e grava nos dispositivos padrão do Windows, e o misturador dela (`amixer`, `alsamixer`) é o volume e o mudo deles: alterá-lo altera-os no Windows. Como numa placa sem mixagem em hardware, um programa por vez detém cada dispositivo `hw`, deste contêiner ou de outro que tenha recebido a placa (outro recebe `Resource busy`), e o dispositivo `default` passa por `dmix` e `dsnoop`, que o compartilham (com `/dev/snd/timer`). Também como no Linux: as páginas de status e controle podem ser mapeadas, os dois sentidos podem ser ligados (link), descritores podem ser passados a outro processo, e os nós são `root:audio` (gid 29) com modo 0660. MIDI também funciona: o sequenciador (`/dev/snd/seq`, de modo que `aplaymidi`, `aconnect`, `aseqdump` e sintetizadores de software se enxergam, inclusive entre contêineres, como num só host Linux) tem uma porta `Midi Through` e, para a placa 0, uma porta para cada dispositivo MIDI do Windows, que `/dev/snd/midiC0D0` (`amidi`) entrega como MIDI bruto. Como numa placa de som USB, não há dispositivo `hwdep`.
- O servidor roda dentro do sandbox, e dele só saem números e amostras. O som precisa do sandbox. Um contêiner que não recebeu o microfone não consegue usá-lo, e um sem `--gui` não consegue abrir janelas nem usar a área de transferência.
- Módulos são carregados e descarregados com `pactl load-module`: `module-null-sink`, `module-loopback`, `module-remap-sink`, `module-virtual-sink`, `module-combine-sink`, `module-null-source`, `module-remap-source`, `module-virtual-source`, `module-pipe-sink`, `module-pipe-source`, `module-native-protocol-unix` e `module-native-protocol-tcp`. Cada saída tem uma fonte de monitor. O monitor da saída do Windows grava tudo o que o Windows toca quando o contêiner pode gravar, e só o som do contêiner nos demais casos.
- O cache de amostras (`pactl upload-sample` e `play-sample`) e a memória compartilhada entre cliente e servidor (POSIX e memfd) funcionam. Também funcionam o `module-echo-cancel` (um filtro adaptativo tira do microfone o que a saída toca), o `module-ladspa-sink` (o plugin é código Linux da imagem, executado como um programa do contêiner com a biblioteca C dele, musl ou glibc), o `module-equalizer-sink` (ajustado por D-Bus como no PulseAudio, depois de `load-module module-dbus-protocol`; o `qpaeq` o encontra por `PULSE_DBUS_SERVER`, já definido, ou por `org.PulseAudio.ServerLookup1` no barramento de sessão, assim que os programas que usam o som têm um), o `module-simple-protocol-tcp` e `-unix`, o `parec --monitor-stream` e o aviso a um stream de que ele foi movido.

## Drivers de log

`--log-driver`/`--log-opt` e o `logging` do Compose aceitam os drivers do Docker com as mesmas opções e mensagens:

| Driver | Para onde vai o log |
| --- | --- |
| `json-file` (padrão), `local` | `containers\<name>\log`, com rotação por `max-size` e `max-file` |
| `none` | lugar nenhum; `logs` é recusado |
| `syslog` | `udp://`, `tcp://` ou `tcp+tls://` (`syslog-tls-ca-cert`, `-cert`, `-key`, `-skip-verify`), RFC 3164 ou 5424; `unix://` e `unixgram://` para um socket que um contêiner abriu numa pasta ou volume compartilhado, indicado pelo caminho na máquina (`unix:///C:/dados/log.sock`) |
| `gelf` | `udp://` (comprimido, em pedaços) ou `tcp://` |
| `fluentd` | `tcp://` ou `tls://`, ou `unix://` (como no syslog), com modo assíncrono, confirmações e novas tentativas |
| `splunk` | o HTTP Event Collector, no formato `inline`, `json` ou `raw` |
| `awslogs` | CloudWatch Logs; credenciais das variáveis `AWS_*`, de `~/.aws/credentials`, do endpoint de contêiner ou do papel da instância EC2, que também dá a região |
| `journald`, `gcplogs`, `etwlogs` | o erro que o Docker dá num host Linux sem o journal, sem credenciais do Google ou sem o plugin |

Os drivers que enviam o log para fora também guardam uma cópia local para o `logs` (dual logging): `cache-max-size` (20m), `cache-max-file` (5) e `cache-disabled`. `tag`, `labels`, `labels-regex`, `env`, `env-regex`, `mode=non-blocking` e `max-buffer-size` funcionam como no Docker. Um driver que não alcança o servidor impede o contêiner de iniciar. O TLS confia nas autoridades do Windows.

## Opções globais do Compose

- `--ansi always|never|auto` e `--no-ansi` controlam o prefixo colorido dos serviços em `up` e `logs` (uma cor por serviço, como o Compose faz).
- `--compatibility` nomeia os contêineres `<projeto>_<serviço>_<n>`, como o Compose v1.
- `--all-resources` também cria e lista as redes e os volumes que nenhum serviço usa.
- Serviços que não dependem uns dos outros são iniciados e parados ao mesmo tempo. `--parallel N` (ou `COMPOSE_PARALLEL_LIMIT`) limita quantas imagens são baixadas, e quantos contêineres são iniciados ou parados, de uma vez; por padrão não há limite.
- `config --no-interpolate` deixa `${VAR}` como escrito; `--no-normalize` mostra os arquivos mesclados, sem normalizar; `--no-path-resolution` mantém os caminhos relativos; `--no-consistency` pula as verificações de serviços, redes e volumes não definidos; `--resolve-image-digests` e `--lock-image-digests` fixam cada imagem no digest gravado quando ela foi baixada (uma imagem construída localmente falha, como uma imagem sem registro no Docker).

## Contêineres de outra versão

Depois de uma atualização, os contêineres que o Elfo antigo iniciou continuam rodando com ele, e a linha de comando nova funciona com eles. `stop`, `kill`, `rm`, `restart`, `pause`, `unpause`, `exec`, `cp`, `diff`, `logs`, `inspect`, `port`, `ps`, `compose ps`, `compose stop` e `compose down` agem como em qualquer outro contêiner.

O que precisa das estruturas que a outra versão guarda na memória é recusado com uma mensagem que termina em `another version of Elfo started it, restart it with this one`: `--pid container:x`, `--ipc container:x`, `--network container:x`, um volume `tmpfs` que o contêiner monta e o `top` de um contêiner da 0.2.4 ou anterior. O `stats` mostra `--` em `PIDS` com a mesma mensagem, e a API deixa `pids_stats` vazio. O `--pid host` e o `--ipc host` iniciam sem os contêineres da outra versão e dizem o nome deles uma vez no stderr. Sockets Unix, por caminho ou por nome abstrato, não se encontram entre versões. O `elfo restart` inicia o contêiner de novo com a versão nova.

## API do Docker

O `elfo api` serve a Docker Engine API (versão 1.47), para que o `docker` CLI, o `docker compose`, SDKs e IDEs funcionem com o Elfo.

```powershell
elfo api
```

```powershell
docker -H npipe:////./pipe/elfo_engine ps
```

Sem `-H`, ele escuta no named pipe `npipe:////./pipe/elfo_engine`, que só o seu usuário do Windows consegue abrir. O `-H` também aceita `tcp://127.0.0.1:2375` e `unix://<caminho>`, e pode ser repetido. Um endereço TCP não tem autenticação: quem o alcança controla o Elfo. A variável `DOCKER_HOST` aponta um cliente para o servidor no terminal inteiro.

O `docker build`, o `docker buildx build` e o `docker compose build` funcionam com as configurações padrão: a API serve o serviço de controle do BuildKit e a sessão do cliente (contexto, contextos nomeados, segredos, credenciais de registry e saídas `-o`). `DOCKER_BUILDKIT=0` continua selecionando o builder clássico. `docker buildx du`, `docker builder prune` e `docker buildx history` (`ls`, `inspect`, `logs`, `rm`) leem o mesmo cache e os últimos 50 builds (`ELFO_HOME\buildhistory`).

O `attach` pela API é igual ao da linha de comando: o fluxo assumido (hijack), com a saída de erro à parte quando não há terminal, e o websocket (`/containers/{id}/attach/ws`), ambos com entrada, `detachKeys` e quantos clientes ao mesmo tempo se queira. Como no Docker, pela API o fim da entrada de um cliente encerra também o que ele recebe, a não ser que o contêiner tenha terminal ou que a entrada dele acabe com a desse cliente (`StdinOnce`).

O tamanho da janela de um terminal acompanha o cliente (`resize` de contêineres e execs), e o programa é avisado com `SIGWINCH`.

Um contêiner recebe o socket com `-v /var/run/docker.sock:/var/run/docker.sock`, `--use-api-socket` ou `use_api_socket` no Compose; nesse caso o Elfo serve a API para ele, sem o `elfo api` rodando. Como no Docker, esse contêiner controla as imagens, os contêineres e os volumes, e pode montar qualquer pasta que o seu usuário consiga ler.

## Comandos relacionados

`ps`, `inspect`, `top`, `stats`, `port`, `events`, `volume`, `network`, `system`, `version`, `info`, `images`, `tag`, `rmi`, `save`, `import`, `history`, `commit`, `login`, `logout`, `push`, `search`, `prune`, `image prune`, `builder prune` e `create` estão todos implementados. `--format` aceita um subconjunto de templates Go (caminhos de campo, `json`, `index`, `join`, `len`, `lower`, `upper`, `title`, `split`, comparações, `if`, `range`, `with` e o prefixo `table`).

`elfo version` e `elfo info` reportam a plataforma como `linux/amd64`, o storage driver como `elfo-ram` e o isolamento como `appcontainer`.
