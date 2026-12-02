# Builds a versioned release folder: release/v<Version>/{pdf-reader.exe, pdfium.dll, pdf-reader.toml}
#
#   powershell -ExecutionPolicy Bypass -File tools/package-release.ps1 -Version 0.1.0
#
# The folder is intentionally not tracked by git.

param(
    [Parameter(Mandatory = $true)]
    [string]$Version
)

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$library = Join-Path $root "vendor\pdfium\bin\pdfium.dll"
$binary = Join-Path $root "target\release\pdf-reader.exe"

if (-not (Test-Path $binary)) {
    throw "target\release\pdf-reader.exe is missing. Run: cargo build --release"
}
if (-not (Test-Path $library)) {
    throw "vendor\pdfium\bin\pdfium.dll is missing. Run: powershell -File tools/fetch-pdfium.ps1"
}

$destination = Join-Path $root "release\v$Version"
New-Item -ItemType Directory -Force -Path $destination | Out-Null

Copy-Item $binary (Join-Path $destination "pdf-reader.exe") -Force
Copy-Item $library (Join-Path $destination "pdfium.dll") -Force

Push-Location $destination
try {
    # Regenerate the sample configuration so a re-run does not fail on the
    # previous copy (`--init-config` refuses to overwrite an existing file).
    Remove-Item "pdf-reader.toml" -Force -ErrorAction SilentlyContinue
    & ".\pdf-reader.exe" --init-config | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "pdf-reader.exe --init-config failed with exit code $LASTEXITCODE"
    }
    & ".\pdf-reader.exe" --check
    if ($LASTEXITCODE -ne 0) {
        throw "pdf-reader.exe --check failed with exit code $LASTEXITCODE"
    }
}
finally {
    Pop-Location
}

Write-Host "Release ready: $destination"
