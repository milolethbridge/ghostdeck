param(
    [string]$Version = "1.1.0",
    [string]$Arch = "x86_64"
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$VendorDir = Join-Path $RepoRoot "vendor\libghostty-vt"
$ArchiveName = "ghostty-vt-$Version-$Arch-windows-gnu.zip"
$ArchivePath = Join-Path $RepoRoot "vendor\$ArchiveName"
$BaseUrl = "https://release.files.ghostty.org/libghostty-vt/$Version"

New-Item -ItemType Directory -Force -Path $VendorDir | Out-Null

Write-Host "Fetching SHA256SUMS for libghostty-vt $Version..."
$SumsText = (Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS" -UseBasicParsing).Content
if ($SumsText -is [byte[]]) {
    $SumsText = [System.Text.Encoding]::UTF8.GetString($SumsText)
}
$ExpectedLine = ($SumsText -split "`n") | Where-Object { $_ -match [regex]::Escape($ArchiveName) } | Select-Object -First 1
if (-not $ExpectedLine) {
    throw "Could not find $ArchiveName in SHA256SUMS"
}
$ExpectedHash = ($ExpectedLine.Trim() -split "\s+")[0].ToUpperInvariant()

if (-not (Test-Path $ArchivePath)) {
    Write-Host "Downloading $ArchiveName..."
    Invoke-WebRequest -Uri "$BaseUrl/$ArchiveName" -OutFile $ArchivePath -UseBasicParsing
}

$ActualHash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToUpperInvariant()
if ($ActualHash -ne $ExpectedHash) {
    Remove-Item -Force $ArchivePath
    throw "SHA-256 mismatch for $ArchiveName! Expected $ExpectedHash, got $ActualHash"
}
Write-Host "SHA-256 verified: $ActualHash"

Expand-Archive -Path $ArchivePath -DestinationPath $VendorDir -Force
Write-Host "Extracted libghostty-vt $Version into $VendorDir"
