# bootstrap.ps1 -- provision this Windows box for the avio workspace.
#
# Run:  .\scripts\windows\bootstrap.ps1
#
# The Windows counterpart of scripts/bootstrap.sh. It does NOT call into,
# modify, or replace any script under scripts/*.sh -- the Replit/Nix flow is
# left exactly as it is. Both flows write the same gitignored
# .cargo/config.toml with machine-specific values, which is why only one of
# them can be "current" on a given machine.
#
# Idempotent. Safe to re-run.

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

Write-Host ''
Write-Host 'avio -- Windows bootstrap' -ForegroundColor Cyan
Write-Host '=========================' -ForegroundColor Cyan

# --- 0. toolchain sanity ---------------------------------------------------
Write-Step 'Checking prerequisites'

$rust = (rustc --version) 2>$null
if (-not $rust) {
    Write-Fail 'rustc not found.'
    Write-Host '    winget install Rustlang.Rustup' -ForegroundColor Yellow
    exit 1
}
Write-Ok $rust

if ((rustup show active-toolchain 2>$null) -notmatch 'msvc') {
    Write-Warn 'Default Rust toolchain is not an MSVC host.'
    Write-Host '    rustup default stable-x86_64-pc-windows-msvc' -ForegroundColor Yellow
}

$git = (git --version) 2>$null
if ($git) { Write-Ok $git } else { Write-Warn 'git not found' }

# --- 1. MSVC + SDK + libclang ---------------------------------------------
Write-Host ''
& (Join-Path $PSScriptRoot 'setup-msvc-env.ps1')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# --- 2. FFmpeg development build ------------------------------------------
Write-Host ''
& (Join-Path $PSScriptRoot 'setup-ffmpeg.ps1')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$ffmpegDir = Get-ChildItem (Join-Path $AvioDepsRoot 'ffmpeg') -Directory |
    Sort-Object Name -Descending | Select-Object -First 1 -ExpandProperty FullName

# --- 3. cargo env bake -----------------------------------------------------
Write-Host ''
& (Join-Path $PSScriptRoot 'setup-cargo-config.ps1')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# --- 4. baseline -----------------------------------------------------------
Write-Host ''
& (Join-Path $PSScriptRoot 'verify.ps1')
exit $LASTEXITCODE