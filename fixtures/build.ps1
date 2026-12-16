# Builds the test binaries (Linux x86-64, static) with zig, which bundles clang and musl.
# Requires: python -m pip install ziglang
# musl/*.c: linked against musl. nolibc/*.c: no libc (-nostdlib, own _start).
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$target = @('-target', 'x86_64-linux-musl', '-static', '-O2', '-s')
foreach ($src in Get-ChildItem musl/*.c -Exclude cuda.c) {
    python -m ziglang cc @target $src.FullName -o (Join-Path $src.DirectoryName $src.BaseName)
}
# Loads libcuda.so.1 with dlopen, so it needs a dynamic loader (alpine-dyn's ld-musl).
python -m ziglang cc -target x86_64-linux-musl -dynamic -O2 -s musl/cuda.c -o musl/cuda
# One segment for code and constants.
python -m ziglang cc @target -ffreestanding -nostdlib '-Wl,-T,nolibc/rodata.ld' nolibc/rodata.c -o nolibc/rodata
foreach ($src in Get-ChildItem nolibc/*.c -Exclude rodata.c) {
    python -m ziglang cc @target -ffreestanding -nostdlib $src.FullName -o (Join-Path $src.DirectoryName $src.BaseName)
}
# ladspa/amp.c: a plugin for each C library.
python -m ziglang cc -target x86_64-linux-musl -shared -fPIC -O2 -s ladspa/amp.c -o ladspa/amp-musl.so
python -m ziglang cc -target x86_64-linux-gnu.2.17 -shared -fPIC -O2 -s ladspa/amp.c -o ladspa/amp-gnu.so
Get-ChildItem -Recurse -File -Exclude *.c, *.ps1 | Select-Object FullName, Length
