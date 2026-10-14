# play.ps1 — one-line box run for the d3d11_player harness.
#
# Wraps the quoting, logging, and evidence capture that hand-typed commands
# keep getting wrong (spaces/brackets in paths, Start-Process splitting).
# Pure ASCII (docs/20 Part 4). Windows box only.
#
#   .\scripts\windows\play.ps1 "E:\media\video\qwallies\Hum Isliye Zaalim [II6tPwDMmms].webm"
#   .\scripts\windows\play.ps1 "$env:TEMP\pixel1.mp4" -Features "d3d11,d3d11-sw-upload,engine-interop/windows-d3d11va-d3d"
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$File,
    [string]$Features = "d3d11,d3d11-sw-upload,wasapi,engine-interop/windows-d3d11va-d3d",
    [string]$LogLevel = "engine_audio=debug,engine_ffi=debug,engine_decode=debug",
    [int]$WaitSeconds = 90
)
$ErrorActionPreference = "Stop"

$full = (Resolve-Path -LiteralPath $File -ErrorAction SilentlyContinue).Path
if (-not $full) { Write-Output "no such file: $File"; exit 2 }
Write-Output "== file: $full"

$env:RUST_LOG = $LogLevel

$build = cargo build -p engine-ffi --example d3d11_player --features $Features 2>&1
if ($LASTEXITCODE -ne 0) {
    Write-Output "BUILD FAILED (exit=$LASTEXITCODE):"
    $build | Select-String 'error' | Select-Object -First 10 | ForEach-Object { Write-Output "  $($_.Line)" }
    exit 1
}
Write-Output "build ok"

$stamp = Get-Date -Format "HHmmss"
$out = "$env:TEMP\play-$stamp.txt"
$err = "$env:TEMP\play-$stamp.err"
$p = Start-Process "$PWD\target\debug\examples\d3d11_player.exe" -ArgumentList @("`"$full`"") -NoNewWindow -PassThru -RedirectStandardOutput $out -RedirectStandardError $err
$p.WaitForExit($WaitSeconds * 1000) | Out-Null
Write-Output "exit=$($p.ExitCode)"
Write-Output "--- key lines ($err) ---"
Get-Content $err | Select-String 'playing|passthrough|not a D3D11|fit_rect|error|shutdown|backend=|configured' | Select-Object -Last 12 | ForEach-Object { Write-Output "  $($_.Line)" }
Write-Output "--- logs: out=$out err=$err"
