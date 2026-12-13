param(
    [string]$Version = "0.1.0",
    [string]$BinaryPath = "target/release/ghostdeck.exe"
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$IssPath = Join-Path $RepoRoot "packaging\ghostdeck.iss"
$FullBin = Join-Path $RepoRoot $BinaryPath

if (-not (Test-Path $FullBin)) {
    throw "Release binary not found at $FullBin. Run cargo build --release first."
}

$Candidates = @(
    (Get-Command iscc -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source),
    "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
    "C:\Program Files\Inno Setup 6\ISCC.exe",
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) }

$Iscc = $Candidates | Select-Object -First 1
if (-not $Iscc) {
    throw "Inno Setup 6 (ISCC.exe) not found. Install via: winget install JRSoftware.InnoSetup"
}

New-Item -ItemType Directory -Force -Path (Join-Path $RepoRoot "dist") | Out-Null
& $Iscc "/DAppVersion=$Version" "/DBinaryPath=$FullBin" $IssPath
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
Write-Host "Built installer in $(Join-Path $RepoRoot 'dist')"
