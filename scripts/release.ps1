<#
.SYNOPSIS
Builds what a release of Elfo publishes, into target\dist: elfo.exe, the zip, the SHA-256 sums
and the release notes. It changes nothing in git and uploads nothing.

.EXAMPLE
.\scripts\release.ps1                # the version of Cargo.toml
.\scripts\release.ps1 -Tag v0.2.0    # fails unless Cargo.toml says 0.2.0

.NOTES
Publishing is the work of .github\workflows\release.yml, when a tag `v*` is pushed. Versions
follow SemVer (https://semver.org) and commits Conventional Commits 1.0.0
(https://www.conventionalcommits.org), from which the notes are made.
#>
[CmdletBinding()]
param(
    [string]$Tag
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location -LiteralPath $root

function Invoke-Tool {
    $tool, $rest = $args
    & $tool @rest
    if ($LASTEXITCODE -ne 0) { throw "$tool $($rest -join ' ') failed ($LASTEXITCODE)" }
}

$manifest = [IO.File]::ReadAllText((Join-Path $root 'Cargo.toml'))
if ($manifest -notmatch '(?m)^version = "(\d+\.\d+\.\d+)"') { throw 'no version in Cargo.toml' }
$version = $Matches[1]
if ($Tag -and $Tag -ne "v$version") { throw "tag $Tag does not match version $version of Cargo.toml" }
$Tag = "v$version"

# What every release must have in order, before the long steps.
& (Join-Path $PSScriptRoot 'check-release.ps1')
if ($LASTEXITCODE -ne 0) { throw 'check-release.ps1 failed' }

$dist = Join-Path $root 'target\dist'
# The published executable must not carry the paths of who built it.
$flags = $env:RUSTFLAGS
try {
    $env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=~ --remap-path-prefix=$root=elfo -C link-arg=/PDBALTPATH:%_PDB%"
    Invoke-Tool cargo build --release --locked
} finally {
    $env:RUSTFLAGS = $flags
}
New-Item -ItemType Directory -Force -Path $dist | Out-Null
$exe = Join-Path $dist 'elfo.exe'
Copy-Item -LiteralPath (Join-Path $root 'target\release\elfo.exe') -Destination $exe -Force

$package = Join-Path $dist "elfo-$Tag-windows-x86_64.zip"
Compress-Archive -LiteralPath $exe, (Join-Path $root 'LICENSE'), (Join-Path $root 'README.md') `
    -DestinationPath $package -Force
$hashes = foreach ($file in $package, $exe) {
    "$((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLower())  $(Split-Path $file -Leaf)"
}
[IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), ($hashes -join "`n") + "`n")

# The notes: the commits since the last release before this one, read as Conventional Commits.
$previous = Invoke-Tool git tag --list 'v*' --sort=-version:refname |
    Where-Object { [version]$_.Substring(1) -lt [version]$version } | Select-Object -First 1
$lines = @()
if ($version.StartsWith('0.')) { $lines += 'Alpha: not every Linux program runs yet. Please report what fails.', '' }
$lines += 'Download `elfo.exe` (or the zip), put it on your `PATH` and use it like Docker. The executable is not signed, so Windows SmartScreen may ask before the first run.', ''
if ($previous) {
    $log = (Invoke-Tool git log --no-merges '--format=%s%x1f%b%x1e' "$previous..HEAD") -join "`n"
    $commits = foreach ($entry in $log.Split([char]0x1e)) {
        if (-not $entry.Trim()) { continue }
        $subject, $message = $entry.Trim().Split([char]0x1f)
        $type, $scope, $summary, $breaking = 'other', '', $subject, $false
        if ($subject -match '^(?<type>[A-Za-z]+)(\((?<scope>[^)]+)\))?(?<bang>!)?: (?<summary>.+)$') {
            $type, $scope, $summary = $Matches.type.ToLower(), $Matches.scope, $Matches.summary
            $breaking = [bool]$Matches.bang
        }
        if ($message -cmatch '(?m)^BREAKING[ -]CHANGE: ') { $breaking = $true }
        [pscustomobject]@{ Type = $type; Scope = $scope; Summary = $summary; Breaking = $breaking }
    }
    $sections = [ordered]@{
        'Breaking changes' = { $_.Breaking }
        'Features'         = { -not $_.Breaking -and $_.Type -eq 'feat' }
        'Fixes'            = { -not $_.Breaking -and $_.Type -eq 'fix' }
        'Performance'      = { -not $_.Breaking -and $_.Type -eq 'perf' }
        'Other changes'    = { -not $_.Breaking -and $_.Type -notin 'feat', 'fix', 'perf', 'chore' }
    }
    foreach ($title in $sections.Keys) {
        $found = @($commits | Where-Object $sections[$title])
        if (-not $found.Count) { continue }
        $lines += "## $title", ''
        $lines += $found | ForEach-Object {
            if ($_.Scope) { "- **$($_.Scope):** $($_.Summary)" } else { "- $($_.Summary)" }
        }
        $lines += ''
    }
} else {
    $lines += 'First release. See the [documentation](https://erycson.github.io/Elfo/).'
}
[IO.File]::WriteAllText((Join-Path $dist 'notes.md'), ($lines -join "`n") + "`n")
Write-Host "Elfo $Tag is in $dist"
