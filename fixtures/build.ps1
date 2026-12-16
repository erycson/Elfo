# Builds the test binaries (Linux x86-64, static) with zig, which bundles clang and musl.
# Requires: python -m pip install ziglang
# musl/*.c: linked against musl. nolibc/*.c: no libc (-nostdlib, own _start).
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$target = @('-target', 'x86_64-linux-musl', '-static', '-O2', '-s')
foreach ($src in Get-ChildItem musl/*.c) {
    python -m ziglang cc @target $src.FullName -o (Join-Path $src.DirectoryName $src.BaseName)
}
foreach ($src in Get-ChildItem nolibc/*.c) {
    python -m ziglang cc @target -ffreestanding -nostdlib $src.FullName -o (Join-Path $src.DirectoryName $src.BaseName)
}
# ladspa/amp.c: a plugin for each C library.
python -m ziglang cc -target x86_64-linux-musl -shared -fPIC -O2 -s ladspa/amp.c -o ladspa/amp-musl.so
python -m ziglang cc -target x86_64-linux-gnu.2.17 -shared -fPIC -O2 -s ladspa/amp.c -o ladspa/amp-gnu.so
Get-ChildItem -Recurse -File -Exclude *.c, *.ps1 | Select-Object FullName, Length
