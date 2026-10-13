# verify.ps1 -- the Windows baseline.
#
# Run:  .\scripts\windows\verify.ps1
#
# The Linux counterpart is scripts/verify.sh; this file does not touch it.
#
# It establishes the environment itself, so it can be run from a bare shell
# with no prior dot-sourcing.
#
# THE SKIP RULE
#   decode's tests are NOT `required-features`-gated (decode/Cargo.toml gates
#   only the [[example]]). They compile always and self-skip at runtime when
#   the `ffmpeg` feature is off, returning Ok. A green run that decoded
#   nothing is indistinguishable from a green run that really decoded.
#
#   So this script does not just check exit codes -- it counts the SKIP lines
#   the suites emit and FAILS if any appear while the ffmpeg feature is on.
#   That is the acceptance criterion for the Windows FFmpeg setup: the
#   decode tests must actually execute.

param(
    [switch]$SkipFfmpeg,      # only run the pure-Rust baseline
    [switch]$SkipCpal
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Push-Location $repoRoot
$env:CARGO_TERM_COLOR = 'never'

$script:Failures = @()
$script:Checks = 0

function Invoke-Cargo {
    <#
      Runs cargo and returns an object: @{ Code = <exit>; Lines = <string[]> }.

      The parameter is deliberately NOT named $Args -- that is a PowerShell
      automatic variable, and `& cargo @Args` then splats the wrong thing,
      leaving every check to report 0 passed / 0 skipped.

      Why the wrapper: with $ErrorActionPreference = 'Stop' (set in
      common.ps1) PowerShell promotes a native command's STDERR to a
      terminating NativeCommandError. Cargo writes ordinary warnings to
      stderr, so `& cargo ...` would abort on the first benign warning
      (e.g. the `ash` semver-metadata notice) rather than on a real
      failure. So: relax the preference around the call, capture the real
      exit code, restore, and stringify so Select-String can match.
    #>
    param([Parameter(Mandatory)][string[]]$CargoArgList)
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $raw = & cargo @CargoArgList 2>&1
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prev
    }
    # Wrap in an object, NOT a bare @($code, $lines): PowerShell unrolls
    # nested arrays on return, so `@($code, $lines)` flattens to
    # $code followed by each line individually and the caller would read
    # only the FIRST line as the whole output -- silently reporting
    # 0 passed / 0 skipped. That is the exact false-green this script
    # exists to prevent.
    [pscustomobject]@{ Code = $code; Lines = @($raw | ForEach-Object { "$_" }) }
}

function Invoke-Check {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string[]]$CargoArgs,
        [switch]$AllowSkipOutput,     # count SKIP lines and fail if any appear
        [int]$ExpectSkipMax = 0
    )
    $script:Checks++
    Write-Step $Name
    Write-Host "    cargo $($CargoArgs -join ' ')" -ForegroundColor DarkGray

    $c = Invoke-Cargo -CargoArgList $CargoArgs
    $code = $c.Code
    $out  = $c.Lines

    $results = @($out | Select-String -Pattern '(\d+) passed; (\d+) failed')
    $passed = 0; $failed = 0
    foreach ($r in $results) {
        $passed += [int]$r.Matches[0].Groups[1].Value
        $failed += [int]$r.Matches[0].Groups[2].Value
    }

    $skipLines = @($out | Select-String -Pattern '\bSKIP\b')
    # Exclude test *names* that merely contain the word (e.g.
    # `video_decoder_skips_audio_packets`) -- those are real passes.
    $realSkips = @($skipLines | Where-Object { $_.Line -notmatch 'test .*\.\.\. ok' })
    $realSkips = @($realSkips | Where-Object { $_.Line -notmatch '^test .*\.\.\.' })

    $errors = @($out | Select-String -Pattern '^error')

    Write-Host ("    cargo exit={0}  passed={1} failed={2} skip-lines={3}" -f $code, $passed, $failed, $realSkips.Count)

    if ($errors.Count -gt 0) {
        $errors | Select-Object -First 5 | ForEach-Object { Write-Host "      $($_.Line)" -ForegroundColor Red }
    }

    $bad = $false
    if ($code -ne 0) { $bad = $true }
    if ($failed -gt 0) { $bad = $true }
    if ($AllowSkipOutput -and $realSkips.Count -gt $ExpectSkipMax) { $bad = $true }

    if ($bad) {
        Write-Fail $Name
        $script:Failures += $Name
    } else {
        Write-Ok $Name
    }
    return $out
}

# --- environment -----------------------------------------------------------
Write-Step 'Environment'
$msvc = Find-MsvcToolchain
if (-not $msvc) { Write-Fail 'no MSVC toolchain'; exit 1 }
$llvm = Find-LlvmClang
if (-not $llvm) { Write-Fail 'no libclang'; exit 1 }

$ffmpegDir = Get-ChildItem (Join-Path $AvioDepsRoot 'ffmpeg') -Directory -ErrorAction SilentlyContinue |
    Where-Object { Test-Path (Join-Path $_.FullName 'include\libavcodec\avcodec.h') } |
    Sort-Object Name -Descending | Select-Object -First 1 -ExpandProperty FullName

Write-Ok "MSVC $($msvc.Version) / SDK $($msvc.SdkVersion)"
Write-Ok "libclang $llvm"
if ($ffmpegDir) { Write-Ok "ffmpeg  $(Split-Path $ffmpegDir -Leaf)" } else { Write-Warn 'no ffmpeg dev build' }

Enable-AvioEnv -Msvc $msvc -LlvmBin $llvm -FfmpegDir $ffmpegDir

# .cargo/config.toml carries FFMPEG_DIR / LIBCLANG_PATH for the build scripts.
$cfg = Join-Path $repoRoot '.cargo\config.toml'
if (Test-Path $cfg) { Write-Ok '.cargo/config.toml present' }
else { Write-Warn '.cargo/config.toml missing -- run setup-cargo-config.ps1' }

Write-Host ''

# --- 1. stub build ---------------------------------------------------------
Invoke-Check -Name 'cargo check --workspace (stub build)' -CargoArgs @('check','--workspace','--no-default-features') | Out-Null

# --- 2. pure-Rust tests ----------------------------------------------------
# NB: core/src/sync.rs once asserted a 1e-6 tolerance against a live
# Instant and flaked under parallel load on Windows (same family as
# `session_coalesces_rapid_seeks`, docs/02 known debt). Fixed with 5 ms
# bands; this script still surfaces the pass/fail counts so a regression
# cannot silently disappear into a green tick.
Invoke-Check -Name 'cargo test --workspace (pure Rust)' -CargoArgs @('test','--workspace','--no-default-features') | Out-Null

if (-not $SkipFfmpeg) {
    if (-not $ffmpegDir) {
        Write-Fail 'ffmpeg dev build missing -- run setup-ffmpeg.ps1'
        $script:Failures += 'ffmpeg check'
    } else {
        Write-Host ''
        # --- 3. real FFmpeg bindings ---------------------------------------
        Invoke-Check -Name 'cargo check -p engine-decode --features ffmpeg' `
            -CargoArgs @('check','-p','engine-decode','--features','ffmpeg') | Out-Null

        # --- 4. THE ACCEPTANCE CHECK: decode tests must actually RUN --------
        Write-Step 'cargo test -p engine-decode --features ffmpeg (must EXECUTE, not skip)'
        Write-Host '    cargo test -p engine-decode --features ffmpeg -- --nocapture' -ForegroundColor DarkGray
        $c = Invoke-Cargo -CargoArgList @('test','-p','engine-decode','--features','ffmpeg','--','--nocapture')
        $code = $c.Code
        $o = $c.Lines
        $script:Checks++

        $results = @($o | Select-String -Pattern '(\d+) passed; (\d+) failed')
        $passed = 0; $failed = 0
        foreach ($r in $results) { $passed += [int]$r.Matches[0].Groups[1].Value; $failed += [int]$r.Matches[0].Groups[2].Value }

        # A real skip is a line that STARTS with SKIP (that is how the suites
        # print it, e.g. `SKIP: crate built without the 'ffmpeg' feature` and
        # `SKIP h264  ...`). Test-name lines start with `test `.
        $realSkips = @($o | Where-Object { $_ -match '^\s*SKIP\b' })

        Write-Host ("    EXECUTED={0}  FAILED={1}  SKIPPED={2}" -f $passed, $failed, $realSkips.Count)
        if ($realSkips.Count -gt 0) {
            Write-Host '    skip lines (each one is a test that did NOT run):' -ForegroundColor Yellow
            $realSkips | Select-Object -First 10 | ForEach-Object { Write-Host "      $_" -ForegroundColor Yellow }
        }

        if ($code -ne 0 -or $failed -gt 0 -or $realSkips.Count -gt 0) {
            Write-Fail 'decode tests did not fully execute (this is the green-that-ran-nothing failure mode)'
            $script:Failures += 'decode execute-vs-skip'
        } else {
            Write-Ok "decode tests executed: $passed passed, 0 skipped"
        }
    }
}

if (-not $SkipCpal) {
    Write-Host ''
    Write-Step 'cargo check -p engine-audio --features cpal-output'
    Write-Host '    NOTE: cpal-output is the interim CROSS-PLATFORM audio shim (cpal + rubato).' -ForegroundColor DarkGray
    Write-Host '    It is NOT avio'"'"'s native WASAPI backend -- that is unwritten Phase-5 work' -ForegroundColor DarkGray
    Write-Host '    (docs/08-audio-design.md). This only proves the interim shim links on Windows.' -ForegroundColor DarkGray
    $script:Checks++
    $c = Invoke-Cargo -CargoArgList @('check','-p','engine-audio','--features','cpal-output')
    if ($c.Code -eq 0) { Write-Ok 'cpal interim backend links on Windows' }
    else { Write-Fail 'cpal-output check failed'; $script:Failures += 'cpal' }
}

# --- 5. header drift -------------------------------------------------------
Write-Host ''
Invoke-Check -Name 'cargo xtask check-header' -CargoArgs @('xtask','check-header') | Out-Null

Pop-Location

# --- summary ---------------------------------------------------------------
Write-Host ''
if ($script:Failures.Count -eq 0) {
    Write-Host "WINDOWS BASELINE GREEN -- $($script:Checks) checks" -ForegroundColor Green
    exit 0
} else {
    Write-Host "WINDOWS BASELINE RED -- $($script:Failures.Count) of $($script:Checks) failed:" -ForegroundColor Red
    $script:Failures | ForEach-Object { Write-Host "    - $_" -ForegroundColor Red }
    exit 1
}