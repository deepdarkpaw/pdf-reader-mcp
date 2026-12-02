# Downloads the PDFium shared library into vendor/pdfium.
#
#   powershell -ExecutionPolicy Bypass -File tools/fetch-pdfium.ps1
#
# The library is intentionally not committed: it is a binary artifact.

$ErrorActionPreference = "Stop"

$arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x64" }
$asset = "pdfium-win-$arch.tgz"
$url = "https://github.com/bblanchon/pdfium-binaries/releases/latest/download/$asset"

$root = Split-Path -Parent $PSScriptRoot
$destination = Join-Path $root "vendor\pdfium"
$archive = Join-Path $env:TEMP $asset

New-Item -ItemType Directory -Force -Path $destination | Out-Null

Write-Host "Downloading $url"
Invoke-WebRequest -Uri $url -OutFile $archive -UseBasicParsing

Write-Host "Extracting to $destination"
tar -xzf $archive -C $destination
if ($LASTEXITCODE -ne 0) {
    throw "tar failed with exit code $LASTEXITCODE"
}
Remove-Item $archive -Force

$library = Join-Path $destination "bin\pdfium.dll"
if (-not (Test-Path $library)) {
    throw "pdfium.dll was not found in the downloaded archive"
}

Write-Host "PDFium ready: $library"
Write-Host "Rebuild with: cargo build"
