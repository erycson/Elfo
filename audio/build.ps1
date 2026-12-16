# Builds the LADSPA plugin host of module-ladspa-sink, once for each C library (needs Zig:
# python -m pip install ziglang). The binaries are tracked.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
python -m ziglang cc -target x86_64-linux-musl -dynamic -O2 -s -o ladspa-host-musl ladspa-host.c
if ($LASTEXITCODE) { exit $LASTEXITCODE }
python -m ziglang cc -target x86_64-linux-gnu.2.17 -O2 -s -o ladspa-host-gnu ladspa-host.c -ldl -lm
if ($LASTEXITCODE) { exit $LASTEXITCODE }
