<#
.SYNOPSIS
Makes a version of Elfo and publishes it: version number, tests, build, package, tag, GitHub release.

.EXAMPLE
.\scripts\release.ps1            # the version follows from the commits since the last tag
.\scripts\release.ps1 patch      # asks for it (also: minor, major, or an exact 0.3.0)
.\scripts\release.ps1 -DryRun    # everything up to the package; no commit, tag or upload

.NOTES
Needs git, cargo and the GitHub CLI (`gh auth login`).
Versions follow SemVer (https://semver.org) and commits Conventional Commits 1.0.0
(https://www.conventionalcommits.org): since the last tag, a breaking change (`!` or a
`BREAKING CHANGE:` footer) raises the major number (the minor one while it is 0), `feat` the
minor one, `fix` and `perf` the patch one. The first release is the version in Cargo.toml.
While the version starts with 0 the release is published as a pre-release (alpha).
#>
[CmdletBinding()]
param(
    [string]$Version,
    [switch]$DryRun,
    [switch]$SkipTests,
    # A file with the release notes; by default the commit subjects since the previous tag.
    [string]$Notes
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location -LiteralPath $root
if ($Notes) { $Notes = (Resolve-Path -LiteralPath $Notes).Path }

function Invoke-Tool {
    $tool, $rest = $args
    & $tool @rest
    if ($LASTEXITCODE -ne 0) { throw "$tool $($rest -join ' ') failed ($LASTEXITCODE)" }
}

# Checks first: nothing is changed unless the release can go all the way.
$branch = (Invoke-Tool git rev-parse --abbrev-ref HEAD)
if ($branch -ne 'main') { throw "releases are made from main, not from $branch" }
if (Invoke-Tool git status --porcelain) { throw 'commit or stash the changes first' }
Invoke-Tool git fetch --quiet --tags origin main
if ([int](Invoke-Tool git rev-list --count HEAD..origin/main) -ne 0) { throw 'main is behind origin: pull first' }
if (-not $DryRun) { Invoke-Tool gh auth status | Out-Null }

$manifest = Join-Path $root 'Cargo.toml'
$text = [IO.File]::ReadAllText($manifest)
if ($text -notmatch '(?m)^version = "(\d+)\.(\d+)\.(\d+)"') { throw 'no version in Cargo.toml' }
$major, $minor, $patch = [int]$Matches[1], [int]$Matches[2], [int]$Matches[3]
$current = "$major.$minor.$patch"
$previous = Invoke-Tool git tag --list 'v*' --sort=-version:refname | Select-Object -First 1

# The commits of this release, read as Conventional Commits.
$commits = @()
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
}

if (-not $Version -and $previous -and [version]$current -le [version]$previous.Substring(1)) {
    $Version = if (@($commits | Where-Object Breaking).Count) {
        if ($major) { 'major' } else { 'minor' }
    } elseif (@($commits | Where-Object Type -eq 'feat').Count) {
        'minor'
    } elseif (@($commits | Where-Object Type -in 'fix', 'perf').Count) {
        'patch'
    } else {
        throw "no feat, fix, perf or breaking change since $previous (ask for patch to release anyway)"
    }
}
$next = switch -Regex ($Version) {
    '^$' { $current; break }
    '^major$' { "$($major + 1).0.0"; break }
    '^minor$' { "$major.$($minor + 1).0"; break }
    '^patch$' { "$major.$minor.$($patch + 1)"; break }
    '^\d+\.\d+\.\d+$' { $Version; break }
    default { throw "not a version: $Version (patch, minor, major or x.y.z)" }
}
$tag = "v$next"
if (Invoke-Tool git tag --list $tag) { throw "$tag already exists: ask for a new version (patch, minor, major)" }
if ($previous -and [version]$next -le [version]$previous.Substring(1)) { throw "$next is not above $previous" }
$alpha = $next.StartsWith('0.')
Write-Host "Releasing Elfo $tag$(if ($alpha) { ' (alpha)' })$(if ($DryRun) { ' - dry run' })"

$dist = Join-Path $root 'target\dist'
$committed = $false
$flags = $env:RUSTFLAGS
try {
    if ($next -ne $current) {
        $changed = [regex]::new('(?m)^version = "[^"]*"').Replace($text, "version = `"$next`"", 1)
        [IO.File]::WriteAllText($manifest, $changed)
        Invoke-Tool cargo update --workspace --offline --quiet
    }

    if (-not $SkipTests) {
        Invoke-Tool cargo fmt --check
        Invoke-Tool cargo clippy --all-targets --quiet '--' -D warnings
        Invoke-Tool cargo test --release --quiet
    }

    # The published executable must not carry the paths (and user name) of who built it.
    $env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=~ --remap-path-prefix=$root=elfo -C link-arg=/PDBALTPATH:%_PDB%"
    Invoke-Tool cargo build --release --locked --target-dir $dist
    $exe = Join-Path $dist 'release\elfo.exe'

    $package = Join-Path $dist "elfo-$tag-windows-x86_64.zip"
    Compress-Archive -LiteralPath $exe, (Join-Path $root 'LICENSE'), (Join-Path $root 'README.md') `
        -DestinationPath $package -Force
    $sums = Join-Path $dist 'SHA256SUMS.txt'
    $hashes = foreach ($file in $package, $exe) {
        "$((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLower())  $(Split-Path $file -Leaf)"
    }
    [IO.File]::WriteAllText($sums, ($hashes -join "`n") + "`n")

    $body = Join-Path $dist 'notes.md'
    if ($Notes) {
        Copy-Item -LiteralPath $Notes -Destination $body -Force
    } else {
        $lines = @()
        if ($alpha) { $lines += 'Alpha: not every Linux program runs yet. Please report what fails.', '' }
        $lines += 'Download `elfo.exe` (or the zip), put it on your `PATH` and use it like Docker. The executable is not signed, so Windows SmartScreen may ask before the first run.', ''
        if ($previous) {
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
        [IO.File]::WriteAllText($body, ($lines -join "`n") + "`n")
    }

    if ($DryRun) {
        Write-Host "`nDry run: nothing was committed, tagged or uploaded."
        Write-Host "Package: $package"
        Write-Host "Notes:   $body"
        return
    }

    if ($next -ne $current) {
        Invoke-Tool git commit --quiet -m "chore(release): $tag" -- Cargo.toml Cargo.lock
    }
    $committed = $true
    Invoke-Tool git tag -a $tag -m "Elfo $tag"
    # Branch and tag go together or not at all.
    Invoke-Tool git push --atomic origin main $tag

    $options = @('--title', "Elfo $tag$(if ($alpha) { ' (alpha)' })", '--notes-file', $body, '--verify-tag')
    if ($alpha) { $options += '--prerelease' }
    Invoke-Tool gh release create $tag $package $exe $sums @options
} finally {
    $env:RUSTFLAGS = $flags
    # A dry run or a failure before the commit leaves the version as it was.
    if (-not $committed -and $next -ne $current) {
        git checkout --quiet -- Cargo.toml Cargo.lock
    }
}
