# run.ps1 — Windows equivalent of ffi/tests/c/run.sh.
#
# Run:  .\ffi\tests\c\run.ps1            (from anywhere)
#       .\ffi\tests\c\run.ps1 -Verbose  (per-harness assertion lines)
#
# run.sh is NOT modified. This file mirrors its fixture recipes and its
# compile+run matrix so the C ABI can be exercised on Windows. Both flows
# write to target/c-harness/ (gitignored); *.mp4 is never committed.
#
# Link note: this links the cdylib's IMPORT library
# (target\debug\engine_ffi.dll.lib), NOT the static archive
# (engine_ffi.lib). The static archive would drag Rust `std` objects into
# the link and require ws2_32/ntdll and friends to be re-specified by hand;
# the import lib resolves everything inside engine_ffi.dll, which already
# links FFmpeg itself.

param([switch]$Verbose, [switch]$KeepGoing)

$ErrorActionPreference = 'Stop'
$here    = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo    = (Resolve-Path (Join-Path $here '..\..\..')).Path
$out     = Join-Path $repo 'target\c-harness'
$fix     = Join-Path $out 'fixtures'
$engine  = Join-Path $repo 'target\debug'

. (Join-Path $repo 'scripts\windows\common.ps1')

$script:Results = @()

function Step { param($m) Write-Host "==> $m" -ForegroundColor Cyan }
function Ok   { param($m) Write-Host "    OK   $m" -ForegroundColor Green }
function Bad  { param($m) Write-Host "    FAIL $m" -ForegroundColor Red }

# --- 0. environment --------------------------------------------------------
Step 'Environment'
$msvc = Find-MsvcToolchain
if (-not $msvc) { Bad 'no MSVC toolchain'; exit 1 }
$llvm = Find-LlvmClang
$ffmpegDir = Get-ChildItem (Join-Path $AvioDepsRoot 'ffmpeg') -Directory -ErrorAction SilentlyContinue |
    Where-Object { Test-Path (Join-Path $_.FullName 'include\libavcodec\avcodec.h') } |
    Sort-Object Name -Descending | Select-Object -First 1 -ExpandProperty FullName
if (-not $ffmpegDir) { Bad 'no FFmpeg dev build (run scripts\windows\setup-ffmpeg.ps1)'; exit 1 }

# engine_ffi.dll lives in target\debug, not next to the harness exes
# (target\c-harness), so its directory must be on PATH or every harness dies
# at load with 0xC0000135 STATUS_DLL_NOT_FOUND.
if (($env:PATH -notlike "*$engine*") -and (Test-Path $engine)) {
    $env:PATH = "$engine;" + $env:PATH
}

# FFMPEG_DIR / LIBCLANG_PATH also come from .cargo\config.toml, but a bare
# shell may not have run setup-cargo-config.ps1, so set them here too.
$env:FFMPEG_DIR = $ffmpegDir
if ($llvm) { $env:LIBCLANG_PATH = $llvm }
Enable-AvioEnv -Msvc $msvc -LlvmBin $llvm -FfmpegDir $ffmpegDir

# Find-LlvmClang returns the directory CONTAINING libclang.dll, which is the
# same bin\ directory that holds clang.exe.
$clang = if ($llvm) { Join-Path $llvm 'clang.exe' } else { $null }
if (-not $clang -or -not (Test-Path $clang)) {
    $cmd = Get-Command clang.exe -ErrorAction SilentlyContinue
    $clang = if ($cmd) { $cmd.Source } else { $null }
}
if (-not $clang) { Bad 'clang.exe not found (needed to compile the C harnesses)'; exit 1 }
Ok "clang  $(& $clang --version | Select-Object -First 1)"
Ok "ffmpeg $(Split-Path $ffmpegDir -Leaf)"

# Elevation only matters for the Vulkan work (VK_DRIVER_FILES is ignored when
# elevated). Harmless here, but warn so a future GPU run is not silently wrong.
$id = [Security.Principal.WindowsIdentity]::GetCurrent()
if ((New-Object Security.Principal.WindowsPrincipal($id)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host '    WARN elevated shell - fine for C harnesses, but VK_DRIVER_FILES is IGNORED when elevated' -ForegroundColor Yellow
}

# --- 1. build the engine ----------------------------------------------------
Step 'cargo build -p engine-ffi --features linux-vaapi-vulkan'
# The feature is named linux-* but the interop rows it pulls in are cfg-gated,
# so it is the only path that enables engine-decode/ffmpeg. engine-ffi has no
# standalone `ffmpeg` feature.
Push-Location $repo
$prev = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
& cargo build -p engine-ffi --features linux-vaapi-vulkan 2>&1 | Out-Null
$buildOk = ($LASTEXITCODE -eq 0)
$ErrorActionPreference = $prev
Pop-Location
if (-not $buildOk) { Bad 'cargo build failed'; exit 1 }

$importLib = Join-Path $engine 'engine_ffi.dll.lib'
$dll       = Join-Path $engine 'engine_ffi.dll'
foreach ($f in @($importLib, $dll)) {
    if (-not (Test-Path $f)) { Bad "missing artifact $f"; exit 1 }
}
Ok "engine_ffi.dll + import lib"

# --- 2. fixtures (recipes copied verbatim from run.sh sections 2-3) ---------
Step 'Fixtures (run.sh recipes)'
New-Item -ItemType Directory -Force -Path $fix | Out-Null

function Fixture {
    # NOT named $Args -- that is a PowerShell automatic variable, and
    # `& ffmpeg @Args` then splats nothing and every recipe silently fails.
    param([string]$Name, [string[]]$FfmpegArgs)
    $out = Join-Path $fix $Name
    $prev = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    & ffmpeg -hide_banner -loglevel error -y @FfmpegArgs $out 2>&1 | Out-Null
    $rc = $LASTEXITCODE
    $ErrorActionPreference = $prev
    if ($rc -ne 0 -or -not (Test-Path $out) -or (Get-Item $out).Length -eq 0) {
        Bad "fixture $Name failed (ffmpeg exit=$rc)"; return $false
    }
    Ok ("{0,-14} {1,7:N0} bytes" -f $Name, (Get-Item $out).Length)
    return $true
}

$okFixtures = $true
# smoke.mp4 - 2 s so duration lands in smoke.c's [1.5, 2.5] window.
$okFixtures = (Fixture 'smoke.mp4' @('-f','lavfi','-i','testsrc2=size=64x48:rate=25:duration=2','-c:v','mpeg4','-pix_fmt','yuv420p','-g','12','-sc_threshold','0')) -and $okFixtures
# Playlist pair: 1 s each, DIFFERENT sizes so entries are distinguishable by
# acquire width/height rather than by PTS (run.sh:51-52).
$okFixtures = (Fixture 'playA.mp4' @('-f','lavfi','-i','testsrc2=size=64x48:rate=25:duration=1','-c:v','mpeg4','-pix_fmt','yuv420p','-g','12','-sc_threshold','0')) -and $okFixtures
$okFixtures = (Fixture 'playB.mp4' @('-f','lavfi','-i','testsrc2=size=80x60:rate=25:duration=1','-c:v','mpeg4','-pix_fmt','yuv420p','-g','12','-sc_threshold','0')) -and $okFixtures
# A/V pair for lavfi_complex + track_selection.
$okFixtures = (Fixture 'trackAV.mp4' @('-f','lavfi','-i','testsrc2=size=64x48:rate=25:duration=2','-f','lavfi','-i','sine=frequency=440:duration=2','-c:v','mpeg4','-pix_fmt','yuv420p','-g','12','-sc_threshold','0','-c:a','aac','-shortest')) -and $okFixtures
if (-not $okFixtures) { exit 1 }

# --- 3. compile -------------------------------------------------------------
Step 'Compiling harnesses'
$harnesses = @('smoke','props','eof','playlist','node',
               'mpv_lifetime','mpv_file_loading','mpv_lavfi_complex',
               'mpv_options','mpv_track_selection')

$compiled = @{}
foreach ($h in $harnesses) {
    $exe = Join-Path $out "$h.exe"
    $prev = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    & $clang -std=c11 -Wall -Wextra -I (Join-Path $repo 'ffi\include') -I $here `
        (Join-Path $here "$h.c") $importLib -o $exe 2>&1 | Out-Null
    $rc = $LASTEXITCODE
    $ErrorActionPreference = $prev
    if ($rc -ne 0 -or -not (Test-Path $exe)) { Bad "compile $h"; continue }
    $compiled[$h] = $exe
    Ok "compiled $h"
}

# --- 4. run -----------------------------------------------------------------
# Args mirror run.sh: smoke/props/eof take one fixture, playlist takes two,
# track_selection takes video-only + av.
$matrix = [ordered]@{
    'smoke'             = @("$fix\smoke.mp4")
    'props'             = @("$fix\smoke.mp4")
    'eof'               = @("$fix\smoke.mp4")
    'playlist'          = @("$fix\playA.mp4", "$fix\playB.mp4")
    'node'              = @("$fix\smoke.mp4")
    'mpv_lifetime'      = @("$fix\smoke.mp4")
    'mpv_file_loading'  = @("$fix\smoke.mp4")
    'mpv_lavfi_complex' = @("$fix\trackAV.mp4")
    'mpv_options'       = @("$fix\smoke.mp4")
    'mpv_track_selection' = @("$fix\smoke.mp4", "$fix\trackAV.mp4")
}

Write-Host ''
Step 'Running harnesses'
foreach ($h in $harnesses) {
    if (-not $compiled.ContainsKey($h)) { $script:Results += ,@($h,'COMPILE-FAIL',0,0); continue }
    $exe = $compiled[$h]
    $prev = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    $o = & $exe @($matrix[$h]) 2>&1
    $code = $LASTEXITCODE
    $ErrorActionPreference = $prev

    $line  = ($o | Select-String -Pattern 'passed, \d+ failed' | Select-Object -Last 1)
    $pass  = 0; $fail = 0
    if ($line) {
        if ($line.Line -match '(\d+) passed, (\d+) failed') { $pass = [int]$matches[1]; $fail = [int]$matches[2] }
    }
    if ($Verbose) { $o | ForEach-Object { Write-Host "      $_" -ForegroundColor DarkGray } }
    else { $o | Select-String -Pattern '^FAIL' | Select-Object -First 6 | ForEach-Object { Write-Host "      $_" -ForegroundColor Red } }

    $script:Results += ,@($h, $code, $pass, $fail)
    if ($code -eq 0 -and $fail -eq 0) { Ok ("{0,-20} {1,4} passed" -f $h, $pass) }
    else { Bad ("{0,-20} exit={1} passed={2} failed={3}" -f $h, $code, $pass, $fail) }
    if (-not $KeepGoing -and ($code -ne 0 -and $fail -gt 0)) { }
}

# --- summary ----------------------------------------------------------------
# ASSERT ACCOUNTING: 470 on Windows, 472 on Unix. The 2-assert delta is
# eof.c's deliberate platform branch at :197-222 -- `#ifdef __unix__` runs 3
# CHECKs against a real pipe(2) via poll(), the `#else` runs 1 asserting the
# documented -1 return. A Windows box cannot have that pipe, so it loses 2.
# This is NOT a pinned skip and NOT a regression: it is the harness pinning
# the non-Unix contract. If a number here ever moves, diff the per-binary
# lines above rather than the total.
Write-Host ''
$totalPass = ($script:Results | ForEach-Object { $_[2] } | Measure-Object -Sum).Sum
$totalFail = ($script:Results | ForEach-Object { $_[3] } | Measure-Object -Sum).Sum
$red = @($script:Results | Where-Object { $_[1] -ne 0 -or $_[3] -gt 0 })

Write-Host ('=' * 62)
Write-Host ("C ABI HARNESS (Windows): {0} passed, {1} failed across {2} harnesses" -f $totalPass, $totalFail, $script:Results.Count) -ForegroundColor White
if ($red.Count -eq 0) { Write-Host 'ALL GREEN' -ForegroundColor Green; exit 0 }
Write-Host 'RED:' -ForegroundColor Red
$red | ForEach-Object { Write-Host ("    {0,-20} exit={1} passed={2} failed={3}" -f $_[0], $_[1], $_[2], $_[3]) -ForegroundColor Red }
exit 1