# Downloads the pinned PDFium build into vendor/pdfium and verifies its SHA-256.
#
#   powershell -ExecutionPolicy Bypass -File tools/fetch-pdfium.ps1
#
# The library is a binary artifact and is intentionally not committed.
# To upgrade, change $Release and the hashes below, then run the test suite.

$ErrorActionPreference = "Stop"

$Release = "chromium/8193"
$Hashes = @{
    "pdfium-win-x64.tgz"   = "7af887b8d1644395b5b2f536c67e58c8901e6cd5d3ae78b6d1aa94e6cb92017f"
    "pdfium-win-arm64.tgz" = "dc7a249524db527c22bf31158e9ff02374396ed2da6783d85dae7073e92d198e"
}

$arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x64" }
$asset = "pdfium-win-$arch.tgz"
$url = "https://github.com/bblanchon/pdfium-binaries/releases/download/$Release/$asset"

$root = Split-Path -Parent $PSScriptRoot
$destination = Join-Path $root "vendor\pdfium"
$scratch = Join-Path $root ".tmp"
New-Item -ItemType Directory -Force -Path $scratch | Out-Null
$archive = Join-Path $scratch $asset

Write-Host "Downloading $url"
Invoke-WebRequest -Uri $url -OutFile $archive -UseBasicParsing

$actual = (Get-FileHash -Algorithm SHA256 -Path $archive).Hash.ToLowerInvariant()
if ($actual -ne $Hashes[$asset]) {
    Remove-Item $archive -Force
    throw "SHA-256 mismatch for ${asset}: expected $($Hashes[$asset]), got $actual"
}

if (Test-Path $destination) {
    Remove-Item -Recurse -Force $destination
}
New-Item -ItemType Directory -Force -Path $destination | Out-Null

Write-Host "Extracting to $destination"
# Use Windows' bundled bsdtar: a GNU tar earlier on PATH (Git for Windows,
# MSYS2) parses "G:\..." as a remote host and fails.
$tar = Join-Path $env:SystemRoot "System32\tar.exe"
if (-not (Test-Path $tar)) {
    throw "$tar not found; Windows 10 1803 or later is required to extract the archive"
}
& $tar -xzf $archive -C $destination
if ($LASTEXITCODE -ne 0) {
    throw "tar failed with exit code $LASTEXITCODE"
}
Remove-Item $archive -Force

$library = Join-Path $destination "bin\pdfium.dll"
if (-not (Test-Path $library)) {
    throw "pdfium.dll was not found in the downloaded archive"
}

Write-Host "PDFium $Release ready: $library"
Write-Host "Rebuild with: cargo build"
