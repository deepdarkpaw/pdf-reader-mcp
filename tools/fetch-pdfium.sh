#!/usr/bin/env bash
# Downloads the pinned PDFium build into vendor/pdfium and verifies its SHA-256.
#
#   bash tools/fetch-pdfium.sh
#
# The library is a binary artifact and is intentionally not committed.
# To upgrade, change RELEASE and the hashes below, then run the test suite.

set -euo pipefail

RELEASE="chromium/8193"

case "$(uname -s)" in
  Linux)  platform="linux" ;;
  Darwin) platform="mac" ;;
  *)
    echo "Unsupported platform: $(uname -s). On Windows use tools/fetch-pdfium.ps1." >&2
    exit 1
    ;;
esac

case "$(uname -m)" in
  x86_64|amd64) arch="x64" ;;
  arm64|aarch64) arch="arm64" ;;
  *)
    echo "Unsupported architecture: $(uname -m)" >&2
    exit 1
    ;;
esac

asset="pdfium-${platform}-${arch}.tgz"
case "${asset}" in
  pdfium-linux-x64.tgz)   expected="36c4e0662cd8189e43a67632dc39ed895ff80d68d51213058f17cc2d186845d3" ;;
  pdfium-linux-arm64.tgz) expected="b1277515589da87eff56325f56cbd2cf1c7e5a0cf9ab5ef82af46f3690d36792" ;;
  pdfium-mac-x64.tgz)     expected="01d8ffa1fb48a26ce0a397a10f2e2190be2dafeac66342521e57c9752a4e7cf0" ;;
  pdfium-mac-arm64.tgz)   expected="c300f2e27aa33b08d68ca0170491a0d99197eea932f63b817d57745d0ab22ca0" ;;
esac
url="https://github.com/bblanchon/pdfium-binaries/releases/download/${RELEASE}/${asset}"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
destination="${root}/vendor/pdfium"
mkdir -p "${root}/.tmp"
archive="${root}/.tmp/${asset}"

echo "Downloading ${url}"
if command -v curl >/dev/null 2>&1; then
  curl -fsSL "${url}" -o "${archive}"
else
  wget -q "${url}" -O "${archive}"
fi

if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "${archive}" | cut -d' ' -f1)"
else
  actual="$(shasum -a 256 "${archive}" | cut -d' ' -f1)"
fi
if [ "${actual}" != "${expected}" ]; then
  rm -f "${archive}"
  echo "SHA-256 mismatch for ${asset}: expected ${expected}, got ${actual}" >&2
  exit 1
fi

rm -rf "${destination}"
mkdir -p "${destination}"
echo "Extracting to ${destination}"
tar -xzf "${archive}" -C "${destination}"
rm -f "${archive}"

if [ ! -f "${destination}/lib/libpdfium.so" ] && [ ! -f "${destination}/lib/libpdfium.dylib" ]; then
  echo "PDFium library was not found in the downloaded archive" >&2
  exit 1
fi

echo "PDFium ${RELEASE} ready under ${destination}/lib"
echo "Rebuild with: cargo build"
