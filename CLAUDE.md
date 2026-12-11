# Elfo: instruções do projeto

Loader em Rust que executa binários Linux x86-64 no Windows, traduzindo syscalls (int3 + VEH).
Responder ao usuário sempre em português.

## Regras de trabalho

- **Simular internamente o que o Windows não tem:** mmap, /proc, fork, sinais, etc. A RAM controla a simulação, mas os dados ficam em arquivos com o mesmo comportamento. Escrita em arquivo do convidado grava no disco de verdade. Um `MAP_SHARED` com escrita grava de volta no arquivo (munmap, msync, saída).
- **Sem pontas soltas:** quando um degrau ou tarefa termina, testar, rodar clippy (`-D warnings`), atualizar `DEGRAUS.md` e commitar. Não deixar código sem commit ou sem teste.
- **Roadmap em `DEGRAUS.md`** (raiz). Atualizar a tabela de status a cada degrau. Degraus 1 a 6 são o escopo; só parar quando o 6 estiver fechado ou houver bloqueio que só o usuário resolve.
- **Não commitar o degrau 3 à parte**: o usuário pediu para acompanhar os degraus sem commit separado; o commit final reúne o trabalho.

## Ferramentas

- **Compilador das fixtures de teste:** Zig, via `python -m ziglang cc` (target `x86_64-linux-musl`). Script em `fixtures/build.ps1`. Requer `python -m pip install ziglang`. Não há gcc nem clang no PATH.
- **Binários do Alpine** (busybox, musl, busybox dinâmico): baixados por `fixtures/alpine/fetch.ps1` e `fixtures/alpine-dyn/fetch.ps1`. Ficam fora do git.
- **Git Bash:** definir `MSYS_NO_PATHCONV=1` ao passar caminhos `/...` ao loader; senão o Git Bash reescreve `/nonexistent` para `C:/Program Files/Git/...`.
- **Edições em arquivos:** o projeto usa CRLF em parte dos arquivos. Ao editar com Python, preservar o fim de linha de cada arquivo.

## Testes

- `cargo test` roda unitários e integração. Os testes de busybox pulam se o binário não existir.
- `cargo clippy --all-targets -- -D warnings` tem que passar antes do commit.
