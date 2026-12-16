# Builds what `--gpus` puts in a container: libvulkan_elfo.so (the Vulkan driver), libcuda.so.1,
# libnvidia-ml.so.1 and nvidia-smi. They are versioned, so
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

# The names the two NVIDIA libraries export are read from the DLLs of a host that has the card.
if (Test-Path (Join-Path $env:SystemRoot 'System32/nvcuda.dll')) {
    python (Join-Path $PSScriptRoot 'gen_nvidia.py')
}
$nvidia = @{ 'libcuda.so.1' = @(); 'libnvidia-ml.so.1' = @('-DNVML') }
foreach ($name in $nvidia.Keys) {
    $object = Join-Path $PSScriptRoot "../target/$name.o"
    $flags = $nvidia[$name]
    python -m ziglang cc -target x86_64-linux-musl -c -fPIC -O2 -fvisibility=hidden `
        -Wall -Wextra -Wno-unused-function -Wno-unused-parameter @flags `
        (Join-Path $PSScriptRoot 'nvidia.c') -o $object
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    python -m ziglang cc -target x86_64-linux-musl -shared -s -nostdlib "-Wl,-soname,$name" $object `
        -o (Join-Path $PSScriptRoot $name)
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    Get-Item (Join-Path $PSScriptRoot $name) | Select-Object Name, Length
}
python -m ziglang cc -target x86_64-linux-musl -static -Os -s -Wall -Wextra `
    (Join-Path $PSScriptRoot 'smi.c') -o (Join-Path $PSScriptRoot 'nvidia-smi')
if ($LASTEXITCODE) { exit $LASTEXITCODE }
Get-Item (Join-Path $PSScriptRoot 'nvidia-smi') | Select-Object Name, Length
