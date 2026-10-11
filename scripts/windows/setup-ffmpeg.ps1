# setup-ffmpeg.ps1 -- fetch and verify the Windows FFmpeg development build.
#
# Run:  .\scripts\windows\setup-ffmpeg.ps1
#
# WHY THIS BUILD
#   ffmpeg-sys-next (pinned in the workspace Cargo.toml) discovers libraries
#   three ways: FFMPEG_DIR, vcpkg, or pkg-config. We use FFMPEG_DIR because
#   it needs no compiler, no vcpkg build (20-90 min) and no .pc files.
#
#   The Gyan "full_build-shared" package is the only prebuilt Windows FFmpeg
#   that ships BOTH headers and MSVC import libraries (include\ + lib\);
#   the plain winget/yt-dlp FFmpeg packages ship bin\ only, which is not
#   enough for bindgen.
#
#   Version: 8.1.x, to match the ffmpeg-sys-next 8.1.x binding generation.
#   (See README.md "Why 8.1 and not the VM's 7.1" -- this differs from the
#   Replit VM's ffmpeg-full 7.1.1 and that difference is deliberate.)
#
# Idempotent: re-running with the version already present is a no-op.

param(
    [switch]$Quiet,
    [switch]$Force          # re-download even if already present
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

# --- pinned artifact -------------------------------------------------------
$Version    = '8.1.2'
$Package    = "ffmpeg-$Version-full_build-shared"
$Sha256     = 'cba748035c21ce1431d0823c7a3a711f38616f89f87a265dceddf9b7f6749d2d'
$BaseUrl    = 'https://www.gyan.dev/ffmpeg/builds/packages'

$InstallRoot = Join-Path $AvioDepsRoot 'ffmpeg'
$FfmpegDir   = Join-Path $InstallRoot $Package
$CacheDir    = Join-Path $AvioDepsRoot 'cache'

# The files ffmpeg-sys-next actually needs. Asserted after extraction -- this
# is the check that catches "I downloaded the bin-only package" before it
# turns into a confusing bindgen error 90 seconds into a build.
$Required = @(
    'include\libavcodec\avcodec.h',
    'include\libavformat\avformat.h',
    'include\libavutil\version.h',
    'lib\avcodec.lib',
    'lib\avformat.lib',
    'lib\avutil.lib',
    'lib\swscale.lib',
    'lib\swresample.lib'
)

function Test-Install {
    foreach ($rel in $Required) {
        if (-not (Test-Path (Join-Path $FfmpegDir $rel))) { return $false }
    }
    return $true
}

if ((Test-Install) -and -not $Force) {
    if (-not $Quiet) {
        Write-Ok "FFmpeg $Version already installed at $FfmpegDir"
        Write-Host ''
        Write-Host "FFMPEG_DIR = $FfmpegDir" -ForegroundColor DarkGray
    }
    exit 0
}

# --- 7-Zip (needed for .7z) -----------------------------------------------
$sevenZip = 'C:\Program Files\7-Zip\7z.exe'
if (-not (Test-Path $sevenZip)) {
    if (-not $Quiet) { Write-Step 'Installing 7-Zip (required to unpack .7z)' }
    winget install --id 7zip.7zip --exact --accept-source-agreements `
        --accept-package-agreements --disable-interactivity | Out-Null
    if (-not (Test-Path $sevenZip)) {
        Write-Fail '7-Zip install failed. Install it manually and re-run: winget install 7zip.7zip'
        exit 1
    }
}

New-Item -ItemType Directory -Force -Path $CacheDir  | Out-Null
New-Item -ItemType Directory -Force -Path $InstallRoot | Out-Null

$archive = Join-Path $CacheDir "$Package.7z"

# --- download --------------------------------------------------------------
if (-not (Test-Path $archive) -or $Force) {
    if (-not $Quiet) { Write-Step "Downloading FFmpeg $Version (shared, with dev files)" }
    $url = "$BaseUrl/$Package.7z"
    try {
        Invoke-WebRequest -Uri $url -OutFile $archive -UseBasicParsing -TimeoutSec 900
    } catch {
        Write-Fail "Download failed: $($_.Exception.Message)"
        Write-Host "    $url" -ForegroundColor DarkGray
        exit 1
    }
}

# --- verify (planner-required: SHA-256 before unpacking) -------------------
if (-not $Quiet) { Write-Step 'Verifying SHA-256' }
$actual = (Get-FileHash $archive -Algorithm SHA256).Hash.ToLowerInvariant()
if ($actual -ne $Sha256) {
    Write-Fail 'Checksum mismatch -- refusing to unpack.'
    Write-Host "    expected $Sha256"
    Write-Host "    actual   $actual"
    Write-Host '    The pinned hash is in this script; if FFmpeg was legitimately'
    Write-Host '    re-released, update $Sha256 and $Version together and re-run.'
    exit 1
}
if (-not $Quiet) { Write-Ok 'checksum matches the pinned hash' }

# --- extract ---------------------------------------------------------------
if (-not $Quiet) { Write-Step 'Extracting' }
if (Test-Path $FfmpegDir) { Remove-Item $FfmpegDir -Recurse -Force }
$staging = Join-Path $CacheDir 'staging'
if (Test-Path $staging) { Remove-Item $staging -Recurse -Force }
& $sevenZip x $archive "-o$staging" -y | Out-Null

$extracted = Get-ChildItem $staging -Directory | Select-Object -First 1
if (-not $extracted) { Write-Fail 'Extraction produced no directory.'; exit 1 }
Move-Item $extracted.FullName $FfmpegDir
Remove-Item $staging -Recurse -Force -ErrorAction SilentlyContinue

# --- assert the dev files are really there ---------------------------------
if (-not $Quiet) { Write-Step 'Asserting development files' }
$missing = @()
foreach ($rel in $Required) {
    $p = Join-Path $FfmpegDir $rel
    if (Test-Path $p) {
        if (-not $Quiet) { Write-Ok $rel }
    } else {
        $missing += $rel
    }
}
if ($missing.Count -gt 0) {
    Write-Fail "This package is missing development files -- it is a bin-only build:"
    $missing | ForEach-Object { Write-Host "      $_" -ForegroundColor Red }
    Write-Host '    ffmpeg-sys-next needs headers AND .lib import libraries.' -ForegroundColor Yellow
    exit 1
}

$dllCount = (Get-ChildItem (Join-Path $FfmpegDir 'bin') -Filter *.dll -ErrorAction SilentlyContinue).Count
if (-not $Quiet) {
    Write-Ok "$dllCount runtime DLLs in bin\ (must be on PATH at runtime)"
    Write-Host ''
    Write-Host "FFMPEG_DIR = $FfmpegDir" -ForegroundColor DarkGray
}