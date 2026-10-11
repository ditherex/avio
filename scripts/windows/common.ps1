# common.ps1 -- shared discovery helpers for the Windows scripts.
#
# Dot-source this; do not execute it.  It defines Find-MsvcToolchain,
# Find-WindowsSdk, Find-LlvmClang and Enable-AvioEnv.
#
# Nothing here writes to the repo.  The only file the Windows flow creates
# inside the checkout is `.cargo/config.toml`, which is gitignored (see
# `.gitignore`) and is the documented machine-specific env bake -- the same
# role `scripts/setup-cargo-config.sh` plays on the Replit/Nix VM.
#
# The Linux scripts under `scripts/*.sh` are NOT touched by anything here.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Where the Windows flow keeps its downloaded native dependencies.
# Overridable so a machine can relocate them; defaults under LOCALAPPDATA
# so nothing lands in Program Files (which needs elevation).
$script:AvioDepsRoot = if ($env:AVIO_DEPS_ROOT) {
    $env:AVIO_DEPS_ROOT
} else {
    Join-Path $env:LOCALAPPDATA 'avio'
}

function Write-Step {
    param([string]$Message)
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Write-Ok {
    param([string]$Message)
    Write-Host "    OK   $Message" -ForegroundColor Green
}

function Write-Warn {
    param([string]$Message)
    Write-Host "    WARN $Message" -ForegroundColor Yellow
}

function Write-Fail {
    param([string]$Message)
    Write-Host "    FAIL $Message" -ForegroundColor Red
}

function Find-MsvcToolchain {
    <#
      Locates the MSVC x64 compiler + Windows SDK without shelling out to
      VsDevCmd.bat (which needs cmd.exe and mutates global state).
      Returns $null when the Build Tools / VS install lacks the C++ workload.
    #>
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path $vswhere)) {
        Write-Warn "vswhere.exe not found; Visual Studio Build Tools appear to be missing."
        return $null
    }

    $installPath = & $vswhere -latest -products * `
        -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
        -property installationPath 2>$null
    if (-not $installPath) {
        Write-Warn "No Visual Studio instance with the MSVC x64/x64 tools component (VC.Tools.x86.x64)."
        return $null
    }

    # Newest MSVC toolset under this install.
    $msvcRoot = Join-Path $installPath 'VC\Tools\MSVC'
    if (-not (Test-Path $msvcRoot)) {
        Write-Warn "MSVC tools root missing under $installPath"
        return $null
    }
    $msvc = Get-ChildItem $msvcRoot -Directory |
        Sort-Object { [version]($_.Name -replace '[^0-9.].*$', '') } -Descending |
        Select-Object -First 1
    if (-not $msvc) { return $null }

    # Newest Windows 10/11 SDK.
    $sdkRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10'
    $sdk = $null
    if (Test-Path (Join-Path $sdkRoot 'Include')) {
        $sdk = Get-ChildItem (Join-Path $sdkRoot 'Include') -Directory |
            Sort-Object { [version]$_.Name } -Descending |
            Select-Object -First 1
    }
    if (-not $sdk) {
        Write-Warn "No Windows SDK found under $sdkRoot"
        return $null
    }

    [pscustomobject]@{
        InstallPath   = $installPath
        MsvcRoot      = $msvc.FullName
        MsvcBin       = Join-Path $msvc.FullName 'bin\Hostx64\x64'
        MsvcLib       = Join-Path $msvc.FullName 'lib\x64'
        MsvcInclude   = Join-Path $msvc.FullName 'include'
        SdkRoot       = $sdkRoot
        SdkVersion    = $sdk.Name
        SdkInclude    = Join-Path $sdkRoot "Include\$($sdk.Name)"
        SdkLib        = Join-Path $sdkRoot "Lib\$($sdk.Name)"
        Version       = $msvc.Name
    }
}

function Find-LlvmClang {
    <#
      bindgen needs libclang. We use the LLVM install that ships a
      libclang.dll; winget id LLVM.LLVM installs to Program Files\LLVM.
      Returns the directory that CONTAINS libclang.dll (this is what
      LIBCLANG_PATH wants -- not the DLL path itself).
    #>
    $candidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'LLVM\bin'),
        (Join-Path $env:ProgramFiles 'LLVM\bin')
    ) | Where-Object { $_ -and (Test-Path $_) }

    foreach ($dir in $candidates) {
        if (Test-Path (Join-Path $dir 'libclang.dll')) { return $dir }
    }
    return $null
}

function Enable-AvioEnv {
    <#
      Puts MSVC, the Windows SDK, libclang and the FFmpeg DLL directory on
      PATH / INCLUDE / LIB for the CURRENT process only.

      Scope note: this is process-scoped on purpose. The Replit flow bakes
      its env into `.cargo/config.toml` because every new VM shell needs it;
      on Windows the equivalent is one dot-source in the shell you build
      from, and `bootstrap.ps1` / `verify.ps1` do that for you.

      FFMPEG_DIR and LIBCLANG_PATH are additionally written to
      `.cargo/config.toml` by setup-cargo-config.ps1, because cargo build
      scripts run in their own environment and do not inherit this shell.
    #>
    param(
        [Parameter(Mandatory)][object]$Msvc,
        [string]$LlvmBin,
        [string]$FfmpegDir
    )

    $sdkLibUm    = Join-Path $Msvc.SdkLib 'um\x64'
    $sdkLibUcrt  = Join-Path $Msvc.SdkLib 'ucrt\x64'

    $prepend = @($Msvc.MsvcBin, $sdkLibUm, $sdkLibUcrt)
    if ($FfmpegDir) { $prepend += (Join-Path $FfmpegDir 'bin') }

    foreach ($p in $prepend) {
        if ((Test-Path $p) -and ($env:PATH -notlike "*$p*")) {
            $env:PATH = "$p;$env:PATH"
        }
    }

    $env:INCLUDE = @(
        $Msvc.MsvcInclude,
        (Join-Path $Msvc.SdkInclude 'ucrt'),
        (Join-Path $Msvc.SdkInclude 'um'),
        (Join-Path $Msvc.SdkInclude 'shared')
    ) -join ';'

    $env:LIB = @($Msvc.MsvcLib, $sdkLibUm, $sdkLibUcrt) -join ';'

    if ($LlvmBin)  { $env:LIBCLANG_PATH = $LlvmBin }
    if ($FfmpegDir) { $env:FFMPEG_DIR = $FfmpegDir }
}