---
title: Instalação
section: Primeiros passos
---

# Instalação

O Elfo é compilado a partir do código-fonte. Não há instalador.

## Requisitos

- Um host Windows de 64 bits. A camada de isolamento usa AppContainer e Job Objects, recursos do Windows 8 em diante; o projeto foi desenvolvido no Windows 11.
- Uma toolchain Rust compatível com a edição 2024 (`edition = "2024"` no `Cargo.toml`).
- Opcional, para as fixtures de teste: Python com o pacote `ziglang` e acesso à rede para baixar pacotes do Alpine.

!!! note "Não verificado"
    As versões mínimas do Windows e do Rust não estão declaradas em nenhum lugar do repositório. Os valores acima são inferidos a partir das APIs e da edição do Cargo.

## Compilar a partir do código-fonte

O pacote Cargo se chama `loader`, e o binário é `loader.exe`.

```powershell
cargo build --release
```

O resultado é `target\release\loader.exe`. Copie-o para qualquer lugar ou adicione sua pasta ao `PATH`. No restante desta documentação, `loader` designa esse executável.

O crate depende de `flate2`, `iced-x86`, `ruzstd`, `saphyr`, `serde_json`, `tar` e `windows-sys`. O Cargo os baixa.

## Fixtures de teste

A suíte de testes executa binários Linux reais. Existem dois tipos de fixtures.

### Programas compilados a partir de C

Pequenos programas em C ficam em `fixtures\musl` (estáticos, ligados ao musl) e `fixtures\nolibc` (freestanding, sem libc). Eles são compilados com o Zig atuando como cross-compiler de C para o alvo `x86_64-linux-musl`. Não é necessário `gcc` nem `clang`.

```powershell
python -m pip install ziglang
.\fixtures\build.ps1
```

O script compila cada arquivo `.c` no próprio local e imprime o tamanho de cada resultado.

### Binários do Alpine

BusyBox, musl, PHP e Python vêm do Alpine Linux v3.21. Eles são baixados sob demanda e não são versionados no git.

```powershell
.\fixtures\alpine\fetch.ps1        # static busybox
.\fixtures\alpine-dyn\fetch.ps1    # dynamic busybox and ld-musl
python fixtures\alpine-php\fetch.py
python fixtures\alpine-py\fetch.py
```

Os testes que precisam desses binários são ignorados, com uma mensagem, quando os arquivos não existem.

## Verificar a instalação

Execute um binário estático das fixtures:

```powershell
.\target\release\loader.exe fixtures\alpine\busybox echo hi world
```

Saída esperada:

```text
hi world
```

Execute a suíte de testes e a verificação de lint:

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```

Sem argumentos, o `loader` imprime seu modo de uso:

```text
usage: loader <program> [args...] | build <rootfs> <compose.yml> -o <image> | run <image> [-f compose.yml] [args...]
```

!!! note "Git Bash"
    No Git Bash, defina `MSYS_NO_PATHCONV=1` ao passar argumentos que começam com `/`. Caso contrário, o shell os reescreve como caminhos do Windows. Veja [Solução de problemas](troubleshooting.md).
