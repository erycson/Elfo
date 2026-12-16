# Builds libvulkan_elfo.so, the Vulkan driver `--gpus` puts in a container. It is versioned, so
# `cargo build` needs neither Zig nor the Vulkan headers. Requires: python -m pip install ziglang
$ErrorActionPreference = 'Stop'
$tag = 'v1.4.371'
$headers = Join-Path $PSScriptRoot "../target/vulkan-headers-$tag"
if (-not (Test-Path $headers)) {
    git clone -q --depth 1 --branch $tag https://github.com/KhronosGroup/Vulkan-Headers $headers
}
python (Join-Path $PSScriptRoot 'gen.py') (Join-Path $headers 'registry/vk.xml')
$object = Join-Path $PSScriptRoot '../target/libvulkan_elfo.o'
$library = Join-Path $PSScriptRoot 'libvulkan_elfo.so'
# Compiled and linked apart: compiling needs the libc headers, linking must not take the library.
python -m ziglang cc -target x86_64-linux-musl -c -fPIC -O2 -fvisibility=hidden `
    -Wall -Wextra -Wno-unused-function -Wno-unused-parameter -Wno-missing-field-initializers -I (Join-Path $headers 'include') `
    (Join-Path $PSScriptRoot 'icd.c') -o $object
if ($LASTEXITCODE) { exit $LASTEXITCODE }
python -m ziglang cc -target x86_64-linux-musl -shared -s -nostdlib $object -o $library
if ($LASTEXITCODE) { exit $LASTEXITCODE }
Get-Item (Join-Path $PSScriptRoot 'libvulkan_elfo.so') | Select-Object Name, Length
