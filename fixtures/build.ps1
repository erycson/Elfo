# Gera o hello world estático com musl (zig traz o musl embutido).
# Requer: pip install ziglang
Set-Location $PSScriptRoot
python -m ziglang cc -target x86_64-linux-musl -static -O2 -s hello.c -o hello-musl
python -m ziglang cc -target x86_64-linux-musl -static -O2 -s fs-musl.c -o fs-musl
