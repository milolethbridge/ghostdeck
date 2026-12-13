param(
    [string]$BinaryPath = "target/release/ghostdeck.exe",
    [string]$OutputPath = "dist/ghostdeck-windows-x64.msix"
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$Stage = Join-Path $RepoRoot "dist\msix-stage"
$AssetsDir = Join-Path $Stage "Assets"

Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $Stage
New-Item -ItemType Directory -Force -Path $AssetsDir | Out-Null

Copy-Item (Join-Path $RepoRoot $BinaryPath) (Join-Path $Stage "ghostdeck.exe")
Copy-Item (Join-Path $RepoRoot "packaging\AppxManifest.xml") (Join-Path $Stage "AppxManifest.xml")

# Generate minimalist placeholder PNG icons if custom PNGs are not present
Add-Type -AssemblyName System.Drawing
function New-IconPng([string]$path, [int]$size) {
    $bmp = New-Object System.Drawing.Bitmap($size, $size)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear([System.Drawing.Color]::FromArgb(11, 13, 17))
    $pen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(110, 139, 255), [Math]::Max(2, [int]($size / 16)))
    $pad = [int]($size * 0.22)
    $g.DrawRectangle($pen, $pad, $pad, $size - 2 * $pad, $size - 2 * $pad)
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $pen.Dispose()
    $g.Dispose()
    $bmp.Dispose()
}

New-IconPng (Join-Path $AssetsDir "StoreLogo.png") 50
New-IconPng (Join-Path $AssetsDir "Square44x44Logo.png") 44
New-IconPng (Join-Path $AssetsDir "Square150x150Logo.png") 150

$MakeAppx = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Recurse -Filter "makeappx.exe" -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match "x64" } |
    Sort-Object FullName -Descending |
    Select-Object -First 1

if (-not $MakeAppx) {
    Write-Warning "makeappx.exe not found on this machine; staged MSIX directory at $Stage without packing."
    exit 0
}

New-Item -ItemType Directory -Force -Path (Split-Path -Parent (Join-Path $RepoRoot $OutputPath)) | Out-Null
& $MakeAppx.FullName pack /d $Stage /p (Join-Path $RepoRoot $OutputPath) /o
Write-Host "Built MSIX package: $OutputPath"
