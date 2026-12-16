# Copies glibc's loader and libraries out of Debian's image into fixtures/debian-dyn, with the
# built elfo (cargo build first). The binaries are not committed to git (see .gitignore).
$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '../..')
$env:ELFO_HOME = Join-Path $root 'target/debian-home'
$elfo = Join-Path $root 'target/debug/elfo.exe'
& $elfo run --rm -v "${PSScriptRoot}:/out" debian:trixie-slim sh -c 'cd /lib/x86_64-linux-gnu && cp -L ld-linux-x86-64.so.2 libc.so.6 libm.so.6 libdl.so.2 /out/'
if ($LASTEXITCODE) { exit $LASTEXITCODE }
Get-ChildItem $PSScriptRoot -Exclude *.ps1 | Select-Object FullName, Length
