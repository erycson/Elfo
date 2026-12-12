# Downloads Alpine's dynamic busybox and musl (ld-musl-x86_64.so.1) into fixtures/alpine-dyn.
# Layout: fixtures/alpine-dyn/busybox e fixtures/alpine-dyn/lib/ld-musl-x86_64.so.1.
# The binaries are not committed to git (see .gitignore).
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$base = 'https://dl-cdn.alpinelinux.org/alpine/v3.21/main/x86_64'
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("alpine-dyn-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $pkgs = @('busybox-1.37.0-r15.apk', 'musl-1.2.5-r12.apk')
    foreach ($pkg in $pkgs) {
        Invoke-WebRequest -Uri "$base/$pkg" -OutFile (Join-Path $tmp $pkg)
    }
    New-Item -ItemType Directory -Path (Join-Path $PSScriptRoot 'lib') -Force | Out-Null
    & $tar -xzf (Join-Path $tmp 'busybox-1.37.0-r15.apk') -C $tmp bin/busybox
    Copy-Item (Join-Path $tmp 'bin/busybox') -Destination (Join-Path $PSScriptRoot 'busybox') -Force
    & $tar -xzf (Join-Path $tmp 'musl-1.2.5-r12.apk') -C $tmp lib
    $ld = Join-Path $tmp 'lib/ld-musl-x86_64.so.1'
    Copy-Item $ld -Destination (Join-Path $PSScriptRoot 'lib/ld-musl-x86_64.so.1') -Force
} finally {
    Remove-Item -Recurse -Force $tmp
}
Get-Item busybox, lib/ld-musl-x86_64.so.1 | Select-Object FullName, Length
