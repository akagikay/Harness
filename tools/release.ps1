<#
.SYNOPSIS
    Stage release assets and generate SHA256SUMS in the format the auto-updater
    requires.

.DESCRIPTION
    The auto-updater parses SHA256SUMS as "<64-hex>  <name>" per line. PowerShell's
    Out-File writes CRLF, and an inverted "<name> <hash>" order silently breaks
    every install, so this script writes LF-only, hash-first lines and verifies
    each file's digest before handing anything to `gh release upload`.
#>
param(
    [Parameter(Mandatory = $true)]
    [string]$Version,
    [string]$Repo = 'akagikay/Harness',
    [string]$StageDir = "$env:TEMP\harness-release-$Version",
    # Build before staging. The version check below is the real guard, but a
    # stale binary from a DIFFERENT source version fails that check loudly,
    # while one that was never rebuilt does not - so building is the default.
    [switch]$NoBuild
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$assets = @('harness.exe', 'harness-client.exe', 'harness-server.exe')

if ($Version -notmatch '^v?\d+\.\d+\.\d+$') {
    throw "Version '$Version' is not a dotted version such as 1.2.3."
}
$bare = $Version -replace '^v', ''

# `cargo build --release` honours CARGO_TARGET_DIR; a release staged from a
# temp target dir was invisible here because this path was hard-coded.
$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }

if (-not $NoBuild) {
    Write-Host "Building $bare (target: $targetRoot)"
    & cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
}

New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

foreach ($name in $assets) {
    $src = Join-Path $targetRoot "release\$name"
    if (-not (Test-Path $src)) {
        throw "Missing release binary: $src (run cargo build --release first)"
    }
    Copy-Item $src (Join-Path $StageDir $name) -Force
}

# Version gate: a binary that does not report the version being shipped is a
# stale artifact from another source tree. Round-13 P1-1: `target/release` held
# 1.1.5 binaries while the repo was at 1.1.9, and the script's own hashes
# verified them happily - a clean ship of the wrong build. Ask each binary.
foreach ($name in $assets) {
    $staged = Join-Path $StageDir $name
    $reported = (& $staged --version 2>$null | Out-String).Trim()
    if ($reported -notmatch [regex]::Escape($bare)) {
        throw ("$name reports '$reported', but this release is $bare. " +
               "The staged binaries are from another build - run without -NoBuild, " +
               "or clear $targetRoot\release.")
    }
    if ((Get-Item $staged).Length -lt 1MB) {
        throw "$name staged as $((Get-Item $staged).Length) bytes - that is not a release binary."
    }
    Write-Host "verified $name -> $reported"
}

$lines = foreach ($name in $assets) {
    $hash = (Get-FileHash (Join-Path $StageDir $name) -Algorithm SHA256).Hash.ToLower()
    # LF-only, hash first, two spaces (sha256sum convention).
    "$hash  $name`n"
}
[System.IO.File]::WriteAllText((Join-Path $StageDir 'SHA256SUMS'), ($lines -join ''), (New-Object System.Text.UTF8Encoding($false)))

# Self-check: parse the file back the way the updater does.
$raw = [System.IO.File]::ReadAllBytes((Join-Path $StageDir 'SHA256SUMS'))
if (($raw | Where-Object { $_ -eq 13 }).Count -ne 0) { throw 'SHA256SUMS contains CR bytes' }
$text = [System.Text.Encoding]::UTF8.GetString($raw)
foreach ($line in ($text -split "`n")) {
    if ([string]::IsNullOrWhiteSpace($line)) { continue }
    $parts = $line.Trim() -split '\s+'
    if ($parts.Count -ne 2) { throw "Malformed SHA256SUMS line: $line" }
    if ($parts[0] -notmatch '^[0-9a-f]{64}$') { throw "Not a sha256 digest: $($parts[0])" }
    $actual = (Get-FileHash (Join-Path $StageDir $parts[1]) -Algorithm SHA256).Hash.ToLower()
    if ($actual -ne $parts[0]) { throw "Digest mismatch for $($parts[1])" }
}
Write-Host "SHA256SUMS verified for $Version"
Get-Content (Join-Path $StageDir 'SHA256SUMS')

# Release notes: an operator-supplied file wins, otherwise let gh generate them
# from the commits. Round-13 P1-2: this always passed --notes-file for a file
# nothing ever created, so `gh release create` failed on a missing argument.
$notesFile = Join-Path $StageDir 'RELEASE-NOTES.md'
$notesArgs = if (Test-Path $notesFile) { @('--notes-file', $notesFile) } else { @('--generate-notes') }

# Build the argv and splat it ONCE. Splatting `@notesArgs` at the end of a
# native `& gh release create ...` command inside a script file mangles the
# last argument - gh answered "no matches found for `-`" and no release was
# created, with nothing in the log to say why. Same command, argv first, works.
$ghArgs = @('release','create',"v$bare",
            "$StageDir\harness.exe", "$StageDir\harness-client.exe", "$StageDir\harness-server.exe",
            "$StageDir\SHA256SUMS", '--repo', $Repo, '--title', "Harness v$bare") + $notesArgs

if (Get-Command gh -ErrorAction SilentlyContinue) {
    & gh @ghArgs
    if ($LASTEXITCODE -ne 0) {
        throw "gh release create failed (exit $LASTEXITCODE). The staged assets in $StageDir are intact - retry with: gh @ghArgs"
    }
    Write-Host "Published v$bare to $Repo"
} else {
    Write-Host "gh not found - upload $StageDir manually"
}