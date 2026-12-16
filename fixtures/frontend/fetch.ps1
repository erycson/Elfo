# Saves Docker's Dockerfile frontend (docker/dockerfile:1 and :1-labs, from Docker Hub) for tests/frontend.rs.
$ErrorActionPreference = "Stop"
$root = Resolve-Path "$PSScriptRoot\..\.."
cargo build --manifest-path "$root\Cargo.toml"
$env:ELFO_HOME = "$root\target\frontend-home"
& "$root\target\debug\elfo.exe" pull docker/dockerfile:1
& "$root\target\debug\elfo.exe" pull docker/dockerfile:1-labs
& "$root\target\debug\elfo.exe" save -o "$PSScriptRoot\dockerfile.tar" docker/dockerfile:1 docker/dockerfile:1-labs
