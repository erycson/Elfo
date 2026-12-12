---
title: Instalación
section: Primeros pasos
---

# Instalación

Elfo se compila desde el código fuente. No hay instalador.

## Requisitos

- Un host Windows de 64 bits. La capa de aislamiento usa AppContainer y Job Objects, que son funciones de Windows 8 y posteriores; el proyecto se ha desarrollado en Windows 11.
- Una cadena de herramientas de Rust compatible con la edición 2024 (`edition = "2024"` en `Cargo.toml`).
- Opcional, para los fixtures de prueba: Python con el paquete `ziglang` y acceso a la red para descargar paquetes de Alpine.

!!! note "Sin verificar"
    Las versiones mínimas de Windows y de Rust no figuran en ningún lugar del repositorio. Los valores anteriores se infieren de las API y de la edición de Cargo.

## Compilar desde el código fuente

El paquete de Cargo se llama `loader` y el binario es `loader.exe`.

```powershell
cargo build --release
```

El resultado es `target\release\loader.exe`. Cópialo donde quieras o agrega su carpeta al `PATH`. En el resto de esta documentación se escribe `loader` para referirse a este ejecutable.

El crate depende de `flate2`, `iced-x86`, `ruzstd`, `saphyr`, `serde_json`, `tar` y `windows-sys`. Cargo los descarga.

## Fixtures de prueba

La suite de pruebas ejecuta binarios reales de Linux. Existen dos tipos de fixtures.

### Programas compilados desde C

Los programas pequeños en C están en `fixtures\musl` (estáticos, enlazados con musl) y en `fixtures\nolibc` (independientes, sin libc). Se compilan con Zig actuando como compilador cruzado de C para el destino `x86_64-linux-musl`. No se requiere `gcc` ni `clang`.

```powershell
python -m pip install ziglang
.\fixtures\build.ps1
```

El script compila cada archivo `.c` en su lugar e imprime el tamaño de cada resultado.

### Binarios de Alpine

BusyBox, musl, PHP y Python provienen de Alpine Linux v3.21. Se descargan bajo demanda y no se incluyen en git.

```powershell
.\fixtures\alpine\fetch.ps1        # static busybox
.\fixtures\alpine-dyn\fetch.ps1    # dynamic busybox and ld-musl
python fixtures\alpine-php\fetch.py
python fixtures\alpine-py\fetch.py
```

Las pruebas que necesitan estos binarios se omiten, con un mensaje, cuando faltan los archivos.

## Verificar la instalación

Ejecuta un binario estático de los fixtures:

```powershell
.\target\release\loader.exe fixtures\alpine\busybox echo hi world
```

Salida esperada:

```text
hi world
```

Ejecuta la suite de pruebas y la verificación de lint:

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```

Sin argumentos, `loader` imprime su modo de uso:

```text
usage: loader <program> [args...] | build <rootfs> <compose.yml> -o <image> | run <image> [-f compose.yml] [args...]
```

!!! note "Git Bash"
    En Git Bash, define `MSYS_NO_PATHCONV=1` cuando pases argumentos que empiecen con `/`. De lo contrario, el shell los reescribe como rutas de Windows. Consulta [Solución de problemas](troubleshooting.md).
