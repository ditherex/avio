# setup-msvc-env.ps1 -- put MSVC, the Windows SDK and libclang on PATH.
#
# Run:  .\scripts\windows\setup-msvc-env.ps1
#
# Process-scoped: it only affects the shell it runs in. For a persistent
# effect use `.\scripts\windows\bootstrap.ps1` and then dot-source
# `scripts\windows\common.ps1` + call `Enable-AvioEnv` in your own shell,
# or just rely on verify.ps1 which sets everything up for itself.
#
# This is the Windows counterpart of nothing in scripts/*.sh -- the Linux
# flow gets MSVC-equivalent tooling from nix, so there is no analogue there.

param([switch]$Quiet)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

if (-not $Quiet) { Write-Step 'Locating the MSVC toolchain' }

$msvc = Find-MsvcToolchain
if (-not $msvc) {
    Write-Fail 'No MSVC toolchain found.'
    Write-Host ''
    Write-Host 'Install the C++ build tools:' -ForegroundColor Yellow
    Write-Host '  winget install Microsoft.VisualStudio.BuildTools `'
    Write-Host '    --override "--quiet --wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"'
    Write-Host ''
    exit 1
}

if (-not $Quiet) { Write-Ok "MSVC $($msvc.Version)  ($($msvc.MsvcRoot))" }
if (-not $Quiet) { Write-Ok "Windows SDK $($msvc.SdkVersion)" }

$llvm = Find-LlvmClang
if ($llvm) {
    if (-not $Quiet) { Write-Ok "libclang (bindgen) at $llvm" }
} else {
    Write-Warn 'libclang.dll not found -- ffmpeg-sys-next bindings will not build.'
    Write-Host '    winget install LLVM.LLVM' -ForegroundColor Yellow
}

Enable-AvioEnv -Msvc $msvc -LlvmBin $llvm

if (-not $Quiet) {
    Write-Ok 'Environment set for this process (INCLUDE / LIB / PATH / LIBCLANG_PATH).'
    if (-not $env:FFMPEG_DIR) {
        Write-Warn 'FFMPEG_DIR not set. Run setup-ffmpeg.ps1 before building with --features ffmpeg.'
    }
}