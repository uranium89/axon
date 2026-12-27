"""Regenerate the locked license evidence offline with Python 3.11+ and Cargo."""
import argparse
import csv
import hashlib
import io
import os
from pathlib import Path
import subprocess
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
CACHE = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry/cache"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
# Exact archive manifest declarations for target-only packages whose
# published archives still omit license texts. Preserve an explicit evidence
# tier; these are not in the Linux/WASM/MSVC harness graphs.
MANIFEST_ONLY = {
    "r-efi-5.3.0": "MIT OR Apache-2.0 OR LGPL-2.1-or-later",
    "winapi-i686-pc-windows-gnu-0.4.0": "MIT/Apache-2.0",
    "winapi-x86_64-pc-windows-gnu-0.4.0": "MIT/Apache-2.0",
}


def graph(package, target, edges="normal,build"):
    result = subprocess.check_output(
        ["cargo", "tree", "--locked", "--offline", "-p", package, "--target", target,
         "--edges", edges, "--prefix", "none", "--no-dedupe", "--format", "{p}"],
        cwd=ROOT, text=True)
    return {(line.split()[0], line.split()[1].removeprefix("v"))
            for line in result.splitlines()}


def archive_evidence(key, checksum):
    matches = list(CACHE.glob(f"index.crates.io-*/{key}.crate"))
    if len(matches) != 1:
        raise ValueError(f"expected one cached crates.io archive for {key}")
    data = matches[0].read_bytes()
    if hashlib.sha256(data).hexdigest() != checksum:
        raise ValueError(f"checksum mismatch: {key}")
    texts = {}
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as bundle:
        manifest = tomllib.loads(bundle.extractfile(f"{key}/Cargo.toml").read().decode())
        package = manifest["package"]
        if f"{package['name']}-{package['version']}" != key:
            raise ValueError(f"unexpected manifest for {key}")
        for entry in bundle:
            if entry.isfile() and Path(entry.name).name.lower().startswith(
                    ("license", "licence", "notice", "copyright", "copying")):
                texts[entry.name] = bundle.extractfile(entry).read().decode()
    if not texts:
        raise ValueError(f"missing license evidence: {key}")
    return package["license"], texts


def generate():
    linux = graph("axon-cli", "x86_64-unknown-linux-gnu")
    wasm = graph("axon-web", "wasm32-unknown-unknown")
    server_linux = graph("axon-server", "x86_64-unknown-linux-gnu", "normal,build,dev")
    server_windows = graph("axon-server", "x86_64-pc-windows-msvc", "normal,build,dev")
    table = io.StringIO()
    writer = csv.writer(table, lineterminator="\n")
    writer.writerow(["package", "version", "source", "sha256", "spdx", "linux_cli",
                     "wasm_web", "linux_server_test", "windows_server_test", "evidence", "manifest"])
    groups = {}
    missing = set()
    for p in tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]:
        if "source" not in p:
            if not p["name"].startswith("axon-"):
                raise ValueError(f"review local package {p['name']}")
            continue
        if p["source"] != REGISTRY:
            raise ValueError(f"review new source {p['source']}")
        name, version = pair = p["name"], p["version"]
        key = f"{name}-{version}"
        if key in MANIFEST_ONLY:
            missing.add(key)
            declaration = MANIFEST_ONLY[key]
            tier = "manifest-only"
        else:
            declaration, texts = archive_evidence(key, p["checksum"])
            tier = "archive"
            for path, text in texts.items():
                normalized = "\n".join(line.rstrip() for line in text.splitlines()).strip()
                groups.setdefault(normalized, []).append(path)
        writer.writerow([*pair, p["source"], p["checksum"], declaration.replace("/", " OR "),
                         int(pair in linux), int(pair in wasm),
                         int(pair in server_linux), int(pair in server_windows), tier,
                         f"https://docs.rs/crate/{name}/{version}/source/Cargo.toml"])
    if missing != MANIFEST_ONLY.keys():
        raise ValueError("refresh manifest-only baseline")
    notices = ["Axon third-party notices · review draft",
               "See docs/dependencies.csv for versions, source, checksums and target graphs.",
               "All cached alternatives included. File paths identify the originating crate.",
               "Missing archive notices for the following manifest-only packages:",
               *sorted(missing)]
    for text, paths in sorted(groups.items(), key=lambda item: sorted(item[1])):
        notices.extend(["", "=" * 72, *sorted(paths), "", text])
    return {"docs/dependencies.csv": table.getvalue(), "THIRD_PARTY_NOTICES.txt": "\n".join(notices) + "\n"}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    for filename, content in generate().items():
        path = ROOT / filename
        if args.check:
            if path.read_text(encoding="utf-8") != content:
                raise SystemExit(f"stale {filename}")
        else:
            path.write_text(content, encoding="utf-8", newline="\n")
