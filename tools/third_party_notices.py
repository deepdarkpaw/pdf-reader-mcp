"""Generate THIRD_PARTY_NOTICES.txt for a release build.

Lists every crate linked into the binary for the given target (normal
dependencies only, no dev/build dependencies) with its license expression and
the license/notice files shipped in the crate. Identical license texts are
printed once and referenced afterwards.

    python tools/third_party_notices.py --target x86_64-pc-windows-msvc --out NOTICES.txt

Requires Python 3.10+ and cargo; uses only the standard library.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

LICENSE_PREFIXES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "COPYRIGHT")


def cargo_metadata(root: Path, target: str) -> dict:
    output = subprocess.run(
        [
            "cargo",
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--filter-platform",
            target,
        ],
        cwd=root,
        check=True,
        capture_output=True,
    ).stdout
    return json.loads(output)


def linked_packages(meta: dict) -> list[dict]:
    """Packages reachable from the root through normal (runtime) dependencies."""
    nodes = {node["id"]: node for node in meta["resolve"]["nodes"]}
    root = meta["resolve"]["root"]
    seen: set[str] = set()
    stack = [root]
    while stack:
        package_id = stack.pop()
        if package_id in seen:
            continue
        seen.add(package_id)
        for dep in nodes[package_id]["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    seen.discard(root)
    packages = [pkg for pkg in meta["packages"] if pkg["id"] in seen]
    return sorted(packages, key=lambda pkg: (pkg["name"].lower(), pkg["version"]))


def license_files(package: dict) -> list[Path]:
    directory = Path(package["manifest_path"]).parent
    files = [
        path
        for path in sorted(directory.iterdir())
        if path.is_file() and path.name.upper().startswith(LICENSE_PREFIXES)
    ]
    if package.get("license_file"):
        explicit = directory / package["license_file"]
        if explicit.is_file() and explicit not in files:
            files.append(explicit)
    return files


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--target", required=True, help="Rust target triple of the release")
    parser.add_argument("--out", required=True, type=Path, help="output file")
    args = parser.parse_args()

    root = Path(__file__).resolve().parent.parent
    meta = cargo_metadata(root, args.target)
    packages = linked_packages(meta)

    lines: list[str] = [
        "Third-party software notices for pdf-reader-mcp",
        "=" * 48,
        "",
        "pdf-reader-mcp links the Rust crates listed below. PDFium (pdfium.dll) is",
        "distributed alongside the executable; its license and the licenses of the",
        "libraries it bundles are in the licenses/pdfium directory of this package.",
        "",
        f"Target: {args.target}",
        f"Crates: {len(packages)}",
        "",
    ]

    printed: dict[str, str] = {}
    missing: list[str] = []
    for package in packages:
        label = f"{package['name']} {package['version']}"
        lines.append("-" * 72)
        lines.append(label)
        lines.append(f"License: {package.get('license') or 'see license file'}")
        if package.get("repository"):
            lines.append(f"Repository: {package['repository']}")
        files = license_files(package)
        if not files:
            missing.append(label)
            lines.append("(no license file shipped in the crate; see the license expression above)")
        for path in files:
            text = path.read_text(encoding="utf-8", errors="replace").strip()
            digest = hashlib.sha256(text.encode("utf-8")).hexdigest()
            if digest in printed:
                lines.append(f"[{path.name}: identical to the text printed for {printed[digest]}]")
                continue
            printed[digest] = f"{label} ({path.name})"
            lines.append("")
            lines.append(f"--- {path.name} ---")
            lines.append(text)
        lines.append("")

    args.out.write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"wrote {args.out} ({len(packages)} crates, {len(printed)} distinct license texts)")
    if missing:
        print("crates without a license file: " + ", ".join(missing), file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
