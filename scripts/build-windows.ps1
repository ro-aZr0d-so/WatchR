param(
    [string]$LibMpvDll = "",
    [string]$ExpectedLibMpvSha256 = "",
    [switch]$SkipBuild,
    [switch]$BuildInstaller
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$DistBase = Join-Path $RootDir "dist"
$OutDir = Join-Path $DistBase "WatchR-rust-windows-x86_64"
$ZipPath = Join-Path $DistBase "WatchR-rust-windows-x86_64.zip"
$ReleaseZipPath = Join-Path $DistBase "watchr-windows-x86_64.zip"

function Resolve-LibMpvDll {
    param([string]$ExplicitPath)

    $candidates = @()
    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        $candidates += $ExplicitPath
    }
    if (-not [string]::IsNullOrWhiteSpace($env:WATCHR_LIBMPV_DLL)) {
        $candidates += $env:WATCHR_LIBMPV_DLL
    }
    $candidates += @(
        (Join-Path $RootDir "vendor\windows\libmpv-2.dll"),
        "C:\Program Files\mpv\libmpv-2.dll",
        (Join-Path $env:USERPROFILE "scoop\apps\mpv\current\libmpv-2.dll"),
        "C:\ProgramData\chocolatey\lib\mpv\tools\libmpv-2.dll"
    )

    foreach ($candidate in $candidates) {
        if (-not [string]::IsNullOrWhiteSpace($candidate) -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }

    $cmd = Get-Command "libmpv-2.dll" -ErrorAction SilentlyContinue
    if ($cmd -and $cmd.Source) {
        return $cmd.Source
    }

    return $null
}

$ResolvedDll = Resolve-LibMpvDll -ExplicitPath $LibMpvDll
if (-not $ResolvedDll) {
    Write-Error @"
libmpv-2.dll introuvable pour le package Windows.
Pour construire un bundle autonome :
  1. Téléchargez 'mpv-dev-x86_64' (zhongfly/mpv-winbuild sur GitHub Releases) ou installez mpv via Scoop/Chocolatey.
  2. Placez 'libmpv-2.dll' dans '$RootDir\vendor\windows\libmpv-2.dll'
     OU passez '-LibMpvDll C:\chemin\vers\libmpv-2.dll' (ou définissez WATCHR_LIBMPV_DLL).
"@
    exit 1
}

if (-not [string]::IsNullOrWhiteSpace($ExpectedLibMpvSha256)) {
    $actualDllHash = (Get-FileHash -LiteralPath $ResolvedDll -Algorithm SHA256).Hash.ToLowerInvariant()
    $expectedHash = $ExpectedLibMpvSha256.Trim().ToLowerInvariant()
    if ($actualDllHash -ne $expectedHash) {
        Write-Error "SHA-256 de libmpv-2.dll invalide : attendu $expectedHash, obtenu $actualDllHash"
        exit 1
    }
}

if (-not $SkipBuild) {
    Write-Host "[WatchR] Compilation release Windows..."
    & cargo build --release --locked --manifest-path (Join-Path $RootDir "Cargo.toml")
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
}

$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $RootDir "target" }
$ExePath = Join-Path $TargetDir "release\watchr-rust.exe"
if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
    Write-Error "Binaire introuvable : $ExePath"
    exit 1
}

if (Test-Path -LiteralPath $OutDir) {
    Remove-Item -LiteralPath $OutDir -Recurse -Force
}
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

Copy-Item -LiteralPath $ExePath -Destination (Join-Path $OutDir "watchr-rust.exe") -Force
Copy-Item -LiteralPath $ResolvedDll -Destination (Join-Path $OutDir "libmpv-2.dll") -Force

foreach ($path in @($ZipPath, $ReleaseZipPath)) {
    if (Test-Path -LiteralPath $path) {
        Remove-Item -LiteralPath $path -Force
    }
}
Compress-Archive -Path (Join-Path $OutDir "*") -DestinationPath $ZipPath
Copy-Item -LiteralPath $ZipPath -Destination $ReleaseZipPath -Force

$zipHash = (Get-FileHash -LiteralPath $ReleaseZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -LiteralPath "$ReleaseZipPath.sha256" -Value "$zipHash  watchr-windows-x86_64.zip" -NoNewline

if ($BuildInstaller) {
    $makensis = Get-Command "makensis.exe" -ErrorAction SilentlyContinue
    if (-not $makensis) {
        $makensis = Get-Command "makensis" -ErrorAction SilentlyContinue
    }
    if (-not $makensis) {
        Write-Error "makensis introuvable (installez NSIS : winget install --id=NSIS.NSIS)"
        exit 1
    }
    $nsiPath = Join-Path $RootDir "packaging\windows\watchr.nsi"
    & $makensis.Source "/DDIST_DIR=$OutDir" "/DOUT_FILE=$(Join-Path $DistBase 'WatchR-Setup-x86_64.exe')" $nsiPath
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
}

Write-Host "[WatchR] Package Windows prêt :"
Write-Host "  Dossier : $OutDir"
Write-Host "  Archive : $ZipPath"
Write-Host "  Release : $ReleaseZipPath (sha256: $zipHash)"
Write-Host "  libmpv  : $ResolvedDll"
