<#
.SYNOPSIS
Checks, for the version in Cargo.toml, what every release must have in order. It changes nothing.

.DESCRIPTION
- the version is SemVer, newer than the last tag, and Cargo.lock says the same;
- CHANGELOG.md has a dated section for it;
- every commit since the last tag is a Conventional Commit (https://www.conventionalcommits.org);
- the documentation builds, in the four languages, and shows this version.

release.ps1 runs it first, so every release (and every manual run of the workflow) is checked
before the long steps.

It does not run the tests. Before the tag, the last run of `.github/workflows/ci.yml` for the commit
that is tagged must be green: it runs the whole suite on every push to main, on the same Windows
that builds the release. A tag whose tests fail there stays without a release. To see it:

    gh run list --workflow ci.yml --commit (git rev-parse HEAD)

.EXAMPLE
.\scripts\check-release.ps1
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location -LiteralPath $root

$problems = New-Object System.Collections.Generic.List[string]
function Fail([string]$text) { $problems.Add($text) }

$manifest = [IO.File]::ReadAllText((Join-Path $root 'Cargo.toml'))
if ($manifest -notmatch '(?m)^version = "(\d+\.\d+\.\d+)"') { throw 'no version in Cargo.toml' }
$version = $Matches[1]

# The lock file follows the manifest.
$lock = [IO.File]::ReadAllText((Join-Path $root 'Cargo.lock'))
if ($lock -notmatch '(?ms)\[\[package\]\]\s+name = "elfo"\s+version = "([^"]+)"') {
    Fail 'Cargo.lock has no elfo package'
} elseif ($Matches[1] -ne $version) {
    Fail "Cargo.lock says $($Matches[1]) and Cargo.toml says $version"
}

# Newer than the last release before it.
$tags = @(git tag --list 'v*' --sort=-version:refname) | Where-Object { $_ -match '^v\d+\.\d+\.\d+$' }
$previous = $tags | Where-Object { [version]$_.Substring(1) -lt [version]$version } | Select-Object -First 1
if ($tags -contains "v$version") {
    # Already tagged: what is checked is that tag's own content.
    Write-Host "v$version is tagged already"
}

# The changelog has the section, with a date.
$changelog = [IO.File]::ReadAllText((Join-Path $root 'CHANGELOG.md'))
if ($changelog -notmatch "(?m)^## \[$([regex]::Escape($version))\] - \d{4}-\d{2}-\d{2}\s*$") {
    Fail "CHANGELOG.md has no '## [$version] - YYYY-MM-DD' section"
}

# Conventional Commits since the previous release.
if ($previous) {
    $pattern = '^(feat|fix|perf|docs|test|chore|refactor|build|ci|style|revert)(\([a-z0-9_./-]+\))?!?: \S.*'
    $range = if ($tags -contains "v$version") { "$previous..v$version" } else { "$previous..HEAD" }
    foreach ($subject in @(git log --no-merges --format=%s $range)) {
        if ($subject -notmatch $pattern) {
            # A published history is not rewritten: for a version already tagged this only warns.
            if ($tags -contains "v$version") { Write-Warning "not a Conventional Commit: $subject" }
            else { Fail "not a Conventional Commit: $subject" }
        }
    }
}

# The documentation builds, and says this version in each language.
$env:PYTHONUTF8 = '1'
python docs/build.py | Out-Null
if ($LASTEXITCODE -ne 0) { Fail 'docs/build.py failed' }
foreach ($lang in 'en', 'pt', 'es', 'zh') {
    $index = Join-Path $root "docs\_site\$lang\index.html"
    if (-not (Test-Path -LiteralPath $index)) { Fail "the documentation has no $lang page"; continue }
    if (-not ([IO.File]::ReadAllText($index).Contains($version))) {
        Fail "the $lang documentation does not show version $version"
    }
}

if ($problems.Count) {
    $problems | ForEach-Object { Write-Error $_ -ErrorAction Continue }
    throw "the release of $version is not ready ($($problems.Count) problems)"
}
Write-Host "release $version is in order (previous: $(if ($previous) { $previous } else { 'none' }))"
