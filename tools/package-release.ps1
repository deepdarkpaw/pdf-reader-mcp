# Builds the Windows release archive:
#
#   release/v<Version>/pdf-reader-mcp-v<Version>-windows-x64.zip
#   release/v<Version>/SHA256SUMS.txt
#
#   cargo build --release --locked
#   powershell -ExecutionPolicy Bypass -File tools/package-release.ps1 -Version 0.1.0
#
# The archive holds the executable, the pinned PDFium library, a sample
# configuration, the README, and all license notices. release/ is not tracked
# by git; upload the archive and checksum file to a GitHub release instead.

param(
    [Parameter(Mandatory = $true)]
    [string]$Version
)

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$cargoVersion = (Select-String -Path (Join-Path $root "Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
if ($cargoVersion -ne $Version) {
    throw "Version $Version does not match Cargo.toml ($cargoVersion)"
}

$binary = Join-Path $root "target\release\pdf-reader.exe"
$pdfium = Join-Path $root "vendor\pdfium"
$library = Join-Path $pdfium "bin\pdfium.dll"
if (-not (Test-Path $binary)) {
    throw "target\release\pdf-reader.exe is missing. Run: cargo build --release --locked"
}
if (-not (Test-Path $library)) {
    throw "vendor\pdfium\bin\pdfium.dll is missing. Run: powershell -File tools/fetch-pdfium.ps1"
}

$name = "pdf-reader-mcp-v$Version-windows-x64"
$releaseDir = Join-Path $root "release\v$Version"
$staging = Join-Path $releaseDir $name
$archive = Join-Path $releaseDir "$name.zip"

if (Test-Path $staging) { Remove-Item -Recurse -Force $staging }
if (Test-Path $archive) { Remove-Item -Force $archive }
New-Item -ItemType Directory -Force -Path $staging | Out-Null

Copy-Item $binary (Join-Path $staging "pdf-reader.exe")
Copy-Item $library (Join-Path $staging "pdfium.dll")
Copy-Item (Join-Path $root "README.md") $staging
Copy-Item (Join-Path $root "LICENSE") $staging

$pdfiumLicenses = Join-Path $staging "licenses\pdfium"
New-Item -ItemType Directory -Force -Path $pdfiumLicenses | Out-Null
Copy-Item (Join-Path $pdfium "LICENSE") (Join-Path $pdfiumLicenses "LICENSE-pdfium-binaries.txt")
Copy-Item (Join-Path $pdfium "VERSION") (Join-Path $pdfiumLicenses "VERSION.txt")
Copy-Item (Join-Path $pdfium "licenses\*") $pdfiumLicenses

& python (Join-Path $root "tools\third_party_notices.py") `
    --target x86_64-pc-windows-msvc `
    --out (Join-Path $staging "THIRD_PARTY_NOTICES.txt")
if ($LASTEXITCODE -ne 0) { throw "third_party_notices.py failed with exit code $LASTEXITCODE" }

Push-Location $staging
try {
    & ".\pdf-reader.exe" --init-config | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "pdf-reader.exe --init-config failed with exit code $LASTEXITCODE" }
    & ".\pdf-reader.exe" --check
    if ($LASTEXITCODE -ne 0) { throw "pdf-reader.exe --check failed with exit code $LASTEXITCODE" }
}
finally {
    Pop-Location
}

$logs = Join-Path $staging "logs"
if (Test-Path $logs) { Remove-Item -Recurse -Force $logs }

# Windows PowerShell 5.1's ZipFile writes "\" path separators, which many unzip
# tools reject. Windows' bundled bsdtar writes standard "/" entries.
$tar = Join-Path $env:SystemRoot "System32\tar.exe"
if (-not (Test-Path $tar)) {
    throw "$tar not found; Windows 10 1803 or later is required to build the archive"
}
& $tar -a -c -f $archive -C $releaseDir $name
if ($LASTEXITCODE -ne 0) { throw "tar failed with exit code $LASTEXITCODE" }

$hash = (Get-FileHash -Algorithm SHA256 -Path $archive).Hash.ToLowerInvariant()
$sums = Join-Path $releaseDir "SHA256SUMS.txt"
[System.IO.File]::WriteAllText($sums, "$hash  $name.zip`n", (New-Object System.Text.UTF8Encoding($false)))

$size = "{0:N1} MB" -f ((Get-Item $archive).Length / 1MB)
Write-Host "Release archive: $archive ($size)"
Write-Host "SHA-256: $hash"
