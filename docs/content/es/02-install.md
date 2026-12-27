---
title: Instalación
section: Primeros pasos
---

# Instalación

No hay instalador. Las versiones publicadas están en la [página de Releases](https://github.com/erycson/Elfo/releases) (`elfo.exe` o un zip, con sumas SHA-256); para compilar desde el código fuente, sigue abajo.

## Requisitos

- Un host Windows de 64 bits: Windows 10 1803 o posterior (desarrollado y probado en Windows 11). El gestor de memoria usa los placeholders de memoria de NT, que aparecieron en esa versión.
- Rust 1.89 o posterior (edición 2024).
- Opcional, para los fixtures de prueba: Python con el paquete `ziglang` y acceso a la red para descargar paquetes de Alpine.

## Compilar desde el código fuente

El paquete de Cargo se llama `elfo` y el binario es `elfo.exe`.

```powershell
git clone https://github.com/erycson/Elfo
cd Elfo
cargo build --release
```

El resultado es `target\release\elfo.exe`. Cópialo donde quieras o agrega su carpeta al `PATH`. En el resto de esta documentación se escribe `elfo` para referirse a este ejecutable.

El crate depende de `camellia`, `flate2`, `iced-x86`, `num-bigint`, `p12-keystore`, `png`, `ring`, `rustls`, `rustls-webpki`, `ruzstd`, `saphyr`, `saphyr-parser`, `serde_json`, `tar`, `windows-sys` y `x11rb-protocol`. Cargo los descarga.

Elfo se distribuye bajo la licencia MIT (consulta el archivo `LICENSE`).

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
.\target\release\elfo.exe fixtures\alpine\busybox echo hi world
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

`elfo --help` lista los comandos, `elfo COMANDO --help` muestra el uso y las opciones de uno y `elfo --version` imprime la versión, como en Docker.

!!! note "Git Bash"
    En Git Bash, define `MSYS_NO_PATHCONV=1` cuando pases argumentos que empiecen con `/`. De lo contrario, el shell los reescribe como rutas de Windows. Consulta [Solución de problemas](troubleshooting.md).
