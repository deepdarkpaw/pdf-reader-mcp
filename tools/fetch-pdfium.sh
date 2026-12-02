#!/usr/bin/env bash
# Downloads the PDFium shared library into vendor/pdfium.
#
#   bash tools/fetch-pdfium.sh
#
# The library is intentionally not committed: it is a binary artifact.

set -euo pipefail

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
url="https://github.com/bblanchon/pdfium-binaries/releases/latest/download/${asset}"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
destination="${root}/vendor/pdfium"
archive="$(mktemp -t pdfium-XXXXXX.tgz)"

mkdir -p "${destination}"
echo "Downloading ${url}"
if command -v curl >/dev/null 2>&1; then
  curl -fsSL "${url}" -o "${archive}"
else
  wget -q "${url}" -O "${archive}"
fi

echo "Extracting to ${destination}"
tar -xzf "${archive}" -C "${destination}"
rm -f "${archive}"

if [ ! -f "${destination}/bin/libpdfium.so" ] && [ ! -f "${destination}/bin/libpdfium.dylib" ]; then
  echo "PDFium library was not found in the downloaded archive" >&2
  exit 1
fi

echo "PDFium ready under ${destination}/bin"
echo "Rebuild with: cargo build"
