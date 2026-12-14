---
title: Instalação
section: Primeiros passos
---

# Instalação

Não há instalador. As versões publicadas ficam na [página de Releases](https://github.com/erycson/Elfo/releases) (`elfo.exe` ou um zip, com somas SHA-256); para compilar a partir do código-fonte, veja abaixo.

## Requisitos

- Um host Windows de 64 bits: Windows 10 1803 ou posterior (desenvolvido e testado no Windows 11). O gerenciador de memória usa placeholders de memória do NT, que surgiram nessa versão.
- Rust 1.85 ou posterior (edição 2024).
- Opcional, para as fixtures de teste: Python com o pacote `ziglang` e acesso à rede para baixar pacotes do Alpine.

## Compilar a partir do código-fonte

O pacote Cargo se chama `elfo`, e o binário é `elfo.exe`.

```powershell
git clone https://github.com/erycson/Elfo
cd Elfo
cargo build --release
```

O resultado é `target\release\elfo.exe`. Copie-o para qualquer lugar ou adicione sua pasta ao `PATH`. No restante desta documentação, `elfo` designa esse executável.

O crate depende de `flate2`, `iced-x86`, `ruzstd`, `saphyr`, `saphyr-parser`, `serde_json`, `tar` e `windows-sys`. O Cargo os baixa.

O Elfo é distribuído sob a licença MIT (veja o arquivo `LICENSE`).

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
.\target\release\elfo.exe fixtures\alpine\busybox echo hi world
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

Sem argumentos, o `elfo` imprime seu modo de uso:

```text
usage: loader <program> [args...] | build <rootfs> <compose.yml> -o <image> | run <image> [-f compose.yml] [args...]
```

!!! note "Git Bash"
    No Git Bash, defina `MSYS_NO_PATHCONV=1` ao passar argumentos que começam com `/`. Caso contrário, o shell os reescreve como caminhos do Windows. Veja [Solução de problemas](troubleshooting.md).
