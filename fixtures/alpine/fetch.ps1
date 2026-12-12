# Downloads Alpine's static busybox (apk package) and extracts bin/busybox.static as fixtures/alpine/busybox.
# The binary is not committed to git (see .gitignore).
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$pkg = 'busybox-static-1.37.0-r15.apk'
$url = "https://dl-cdn.alpinelinux.org/alpine/v3.21/main/x86_64/$pkg"
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("alpine-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    Invoke-WebRequest -Uri $url -OutFile (Join-Path $tmp $pkg)
    & $tar -xzf (Join-Path $tmp $pkg) -C $tmp bin/busybox.static
    Copy-Item (Join-Path $tmp 'bin/busybox.static') -Destination 'busybox' -Force
} finally {
    Remove-Item -Recurse -Force $tmp
}
Get-Item busybox | Select-Object FullName, Length
