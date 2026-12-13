param(
    [switch]$Run
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

$CargoBin = "$env:USERPROFILE\.cargo\bin"
$MingwBin = Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages" -Recurse -Filter "dlltool.exe" -ErrorAction SilentlyContinue |
    Select-Object -First 1 -ExpandProperty DirectoryName
if ($MingwBin) {
    $env:PATH = "$CargoBin;$MingwBin;$env:PATH"
} else {
    $env:PATH = "$CargoBin;$env:PATH"
}

if (-not (Test-Path (Join-Path $RepoRoot "vendor\libghostty-vt\ghostty-vt-1.1.0-x86_64-windows-gnu\lib\ghostty-vt-static.lib"))) {
    & (Join-Path $RepoRoot "scripts\fetch-libghostty-vt.ps1")
}

cargo build --release
$Exe = Join-Path $RepoRoot "target\release\ghostdeck.exe"
Write-Host "Built: $Exe"

if ($Run) {
    Start-Process $Exe
}
