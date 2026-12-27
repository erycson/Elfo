---
title: Desenvolvimento
section: Referência
---

# Desenvolvimento

## Build, testes e lint

```powershell
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
```

`cargo clippy --all-targets -- -D warnings` deve passar antes de um commit. Os testes que precisam de binários do Alpine são ignorados quando os binários não existem (veja [Instalação](install.md#fixtures-de-teste)).

Alguns arquivos-fonte usam fins de linha CRLF. Preserve os fins de linha de cada arquivo ao editá-lo com um script.

## Testes

Os testes unitários ficam junto do código. Os testes de integração ficam em `tests\`; eles executam o binário real `elfo` (`env!("CARGO_BIN_EXE_elfo")`) contra as fixtures e definem `ELFO_HOME` como uma pasta temporária. Os helpers compartilhados estão em `tests\common\mod.rs`: `fixture`, `run_loader` e `describe`.

Os arquivos de teste cobrem as principais áreas: `busybox`, `busybox_dyn`, `musl`, `nolibc`, `php`, `python`, `jit`, `junction`, `threads`, `signals`, `processes`, `tmpfork`, `pid`, `pty`, `terminal`, `run_flags`, `files`, `links`, `permissions`, `locks`, `fifo`, `inotify`, `sysv`, `scm`, `cache`, `cache_stores`, `cache_buildkit`, `overlay`, `chroot`, `network`, `network_if`, `ports`, `sandbox`, `image`, `images`, `registry`, `engine`, `compose`, `compose_keys`, `compose_project`, `health`, `resources`, `stores`, `proclinks`, `small_syscalls`, `personality`, `forkmany`, `forkcrowd`, `filerace`, `renames`, `ptrace`, `attach`, `memory_charge`, `commit_limit`, `jobs` e `cut`.

## Fixtures

| Pasta | Conteúdo |
| --- | --- |
| `fixtures\musl` | Programas C compilados estaticamente contra o musl |
| `fixtures\nolibc` | Programas C freestanding |
| `fixtures\alpine`, `alpine-dyn` | BusyBox (estático e dinâmico) do Alpine v3.21 |
| `fixtures\alpine-php`, `alpine-py` | PHP 8.3 e Python 3.12 com dependências |

O `fixtures\build.ps1` compila os programas C com `python -m ziglang cc` para `x86_64-linux-musl`. Os arquivos do Alpine baixados não são versionados.

## Estrutura do repositório

Uma linha por módulo em `src\`.

| Módulo | Finalidade |
| --- | --- |
| `afd` | Espera em sockets pelo AFD poll do NTDLL |
| `alu` | Operações inteiras x86 com flags, para a emulação com prefixo `fs` |
| `api`, `api/*` | Servidor da Docker Engine API |
| `attach` | Os clientes da entrada e da saída de um contêiner: `attach`, `run -t`, `start -a` e a API |
| `build_cache` | Resultados de `RUN` por chave de conteúdo, chaves e registros de cache do BuildKit, destinos de `--cache-to`/`--cache-from` e limpeza |
| `builder` | Opções, contextos e saídas do `docker build` |
| `caps` | Capacidades Linux do contêiner |
| `cli` | Traduz as opções de `docker run` e `create` para um arquivo Compose |
| `compose` | Interpreta um manifesto Compose de um serviço |
| `containers` | Registros, nomes e ids de contêineres |
| `cred` | Verificações de usuário, grupo e permissão do convidado |
| `dockerfile` | Motor de build de Dockerfile |
| `elf`, `elf_image` | Cabeçalhos ELF; mapeamento dos segmentos `PT_LOAD` |
| `engine` | Comandos de contêiner (`stop`, `kill`, `logs`, ...) |
| `exec` | `execve` dentro do mesmo processo |
| `files`, `files/*` | Tabela de descritores de arquivo; cache, disk, etc, fifo, inotify, locks, meta, netlink, objects, ops, overlay, permissions, pipe, pty, scm_rights, sigio, socket, wait |
| `fsemu` | Emulação de instruções com prefixo `fs` |
| `futex` | Filas de espera de futex |
| `health` | Health checks, políticas de reinício e supervisor |
| `heap` | Memória do próprio loader, com uma reserva para quando o Windows não dá mais |
| `hostfs` | Acesso ao disco do host e broker de arquivos |
| `acl` | As permissões que deixam o convidado abrir os próprios volumes |
| `image` | Leitura, build e execução de imagens OCI |
| `images` | Comandos de imagem sobre o store |
| `ipcns` | Namespaces de IPC compartilhados |
| `json` | Suporte mínimo a JSON |
| `layer` | Camada gravável que sobrevive ao processo do contêiner |
| `limits` | Limites de recursos sem cgroups |
| `loader` | Sequência de carga e ambiente do convidado |
| `main` | Despacho de argumentos |
| `mem` | Acesso à memória do convidado |
| `mm` | Gerenciador de memória do convidado |
| `neighbors` | Views entre processos para truncamento |
| `netns` | Um contêiner no namespace de rede de outro |
| `oom` | OOM killer de um contêiner |
| `pidns` | Namespaces de PID compartilhados |
| `ports` | Mapeamento de portas e endereços virtuais |
| `process` | `fork`, `clone`, wait e exit |
| `procfs` | `/proc` virtual |
| `procs` | Auxiliares da árvore de processos do contêiner |
| `ptrace`, `ptrace/*` | `ptrace` e quem pode olhar dentro de outro processo |
| `top` | Os processos de um contêiner como o `ps` os mostra, para o `top` |
| `project` | Comandos do Compose |
| `ram`, `ram/*` | Arquivos em RAM (common, cursor, holder, space) |
| `registry` | Pull, push, autenticação e busca via WinHTTP |
| `regs` | Registradores de contexto da CPU |
| `requests` | O canal de controle de `exec`, `cp` e `diff` |
| `resolve` | Carregamento de projetos Compose |
| `resources` | Volumes, redes, comandos de sistema e eventos |
| `rewrite` | Prova do que é código e patch de `syscall` |
| `sandbox` | Job Object e AppContainer |
| `salvage` | A camada gravável de um contêiner cujo loader foi encerrado à força |
| `scans` | Cache dos resultados de desmontagem em memória compartilhada |
| `section` | Seções NT |
| `sha256` | SHA-256 via BCrypt |
| `shape` | O formato do que builds diferentes compartilham na memória |
| `signals`, `signals/*` | Sinais, entrega e relógios |
| `sites` | Tabela de pontos reescritos |
| `stack` | Pilha inicial do convidado |
| `status` | Registro dos contêineres em execução |
| `store` | Store do `ELFO_HOME` |
| `sys/*` | Tabela de syscalls: `aio`, `fs`, `info`, `io`, `misc`, `network`, `proc`, `wait` |
| `sysv` | IPC SysV |
| `tar` | Leitura e escrita de tar |
| `template` | Subconjunto de templates Go para `--format` |
| `threads` | Threads do convidado |
| `trace` | Log do `LOADER_TRACE` |
| `tree` | Tabela da árvore de processos |
| `tty` | Terminal simulado (`-t`) e disciplina de linha |
| `veh` | Vectored exception handler |
| `yaml` | Tipo de valor YAML sobre o `saphyr` |

Outras pastas: `docs\` gera este site; `examples\` tem um programa de exemplo.

## Regras de projeto

- Simule internamente o que falta no Windows (mmap, `/proc`, fork, sinais); deixe a RAM controlar a simulação.
- Prefira o NTDLL (chamadas `Nt*`, declaradas manualmente) quando ele tiver melhor desempenho que a camada Win32.
- Envie as operações 1:1 direto para o Windows.
- Conclua cada etapa com um teste, uma passagem do clippy e um commit.

### Memória compartilhada entre processos

Contêineres de duas versões do Elfo podem rodar ao mesmo tempo. O que eles encontram na memória compartilhada é conferido quando o Elfo é compilado (`src\shape.rs`):

- Declare toda estrutura que vai para uma seção com nome, ou para a memória dos contêineres, com `shared!(T { campos })` logo depois dela, e acrescente as constantes que definem o formato (`shared!(T { campos } SLOTS, GRAIN)`). Isso dá à estrutura um número, `SHAPE`, que muda com os campos, a ordem, os tipos e as posições deles. Um campo esquecido não compila. O que um módulo guarda na memória dos contêineres também entra no `KEPT` dele.
- Uma seção é criada e aberta com um `Name`. `Name::shaped` põe o número no nome, então duas versões com estruturas diferentes têm cada uma a sua seção. Não há número de versão para aumentar à mão. Só quando um campo passa a significar outra coisa com o mesmo tipo, aumente o `MEANING` ao lado da estrutura.
- As tabelas que coordenam todas as versões da máquina (travas de arquivo, portas, endereços) mantêm um só nome: `Name::fixed`, com o número escrito por `fixed!(T = 0x…)`. Uma mudança faz o build falhar. O formato novo precisa então de um nome próprio e de uma regra para conviver com as versões que só conhecem o antigo.

## Commits e releases

As mensagens de commit seguem [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/) (`tipo(escopo): descrição`; `!` ou um rodapé `BREAKING CHANGE:` marca uma mudança incompatível) e as versões seguem [SemVer](https://semver.org/). Enquanto a versão começa com `0`, o Elfo é alfa e os releases são marcados como pré-release.

O release é feito pelo GitHub Actions (`.github/workflows/release.yml`) quando uma tag `v*` é enviada: ele roda a checagem de formatação, o clippy e os testes no Windows, compila com `scripts/release.ps1` e publica `elfo.exe`, o zip, as somas SHA-256 e notas geradas dos commits desde a tag anterior. A tag precisa coincidir com a versão do `Cargo.toml`.

```powershell
# 1. defina a versão no Cargo.toml e então:
cargo update --workspace
git commit -am "chore(release): v0.2.0"
git tag v0.2.0
git push origin main v0.2.0
```

A suíte inteira também roda no GitHub Actions a cada push na `main` (`.github/workflows/ci.yml`), no Windows que compila os releases; é só informação, e uma tag não espera por ela. Rode a suíte na sua máquina antes da tag: uma tag cuja compilação falha fica sem release, e a correção vem na versão seguinte.

Rodar o workflow manualmente (Actions → release → Run workflow) faz tudo menos publicar, e `.\scripts\release.ps1` gera os mesmos arquivos localmente em `target\dist`.

## Site de documentação

O `docs\build.py` gera o site a partir de `docs\content\<lang>\NN-slug.md`. Ele exige `python -m pip install markdown`. Cada página começa com um bloco de front matter (`title`, `section`), e o prefixo numérico define a ordem.
