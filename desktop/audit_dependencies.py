#!/usr/bin/env python3
"""Fail-closed reviewed native Linux dependency inventory for private GPUI builds."""
import argparse
import hashlib
import json
import pathlib
import re
import subprocess
import tomllib
from collections import Counter

ROOT = pathlib.Path(__file__).resolve().parent
LOCK = ROOT / "Cargo.lock"
REVIEWED = ROOT / "dependencies-reviewed.json"
TARGET = "x86_64-unknown-linux-gnu"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
LOCAL = {"axon-gpui", "axon-core", "axon-buffer", "axon-platform", "axon-syntax"}
PINS = {
    "gpui": "92c8921628e3982138048a3f759d156040a440ca299c99977a8472e4c311035c",
    "gpui_platform": "7efcdfacb024cdf0e542353fb81900d74208ccf616cae844d9e7442a106d42d1",
}
# Reuse the exact already-reviewed Rust syntax graph from the root lock.
SYNTAX_PINS = {
    "streaming-iterator": ("0.1.9", "2b2231b7c3057d5e4ad0156fb3dc807d900806020c5ffa3ee6ff2c8c76fb8520"),
    "tree-sitter": ("0.26.13", "17ebdd3a5a7e28a1890b876fdbd0c3c0fe0a6336cffaa104f11b9f720c9daa29"),
    "tree-sitter-language": ("0.1.9", "d0af592be68c579aa78a16846bd19422978c3c52e438523d45ff5d1bff1f9d4a"),
    "tree-sitter-rust": ("0.24.2", "439e577dbe07423ec2582ac62c7531120dbfccfa6e5f92406f93dd271a120e45"),
}
# Exact declarations observed in the approved official native graph.
PERMISSIVE_DECLARATIONS = {
    "MIT OR Apache-2.0", "MIT", "Apache-2.0 OR MIT", "Unicode-3.0",
    "Apache-2.0", "MIT/Apache-2.0", "MIT OR Apache-2.0 OR Zlib",
    "BSD-3-Clause", "Unlicense OR MIT", "Apache-2.0/MIT",
    "Zlib OR Apache-2.0 OR MIT", "Zlib", "Apache-2.0 OR MIT OR Zlib",
    "Unlicense/MIT", "MIT OR Zlib OR Apache-2.0",
    "BSD-2-Clause OR Apache-2.0 OR MIT",
    "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
    "BSD-3-Clause OR Apache-2.0", "BSD-2-Clause",
    "(MIT OR Apache-2.0) AND Unicode-3.0", "CC0-1.0",
    "MIT / Apache-2.0", "ISC", "Apache-2.0 OR BSL-1.0",
    "0BSD OR MIT OR Apache-2.0", "(Apache-2.0 OR MIT) AND BSD-3-Clause",
}
EXCEPTIONS = {
    ("self_cell", "1.3.0"): ("Apache-2.0 OR GPL-2.0-only", "Apache-2.0 chosen; GPL alternative not selected"),
    ("option-ext", "0.2.0"): ("MPL-2.0", "Unmodified file-level MPL dependency; source/notice obligations reviewed before any distribution; private build only"),
}


def cargo(*args):
    return subprocess.check_output(
        ["cargo", *args, "--manifest-path", str(ROOT / "Cargo.toml"), "--locked", "--offline"],
        text=True,
    )


def inventory():
    lock_bytes = LOCK.read_bytes()
    locked = {(p["name"], p["version"]): p for p in tomllib.loads(lock_bytes.decode())["package"]}
    meta = json.loads(cargo("metadata", "--filter-platform", TARGET, "--format-version", "1"))
    metadata = {(p["name"], p["version"]): p for p in meta["packages"]}
    # metadata may list weak optional edges. cargo tree -e normal,build
    # is the actual compiled Linux graph; no screen capture feature.
    selected = set()
    for line in cargo("tree", "--target", TARGET, "-e", "normal,build", "--prefix", "none", "--format", "{p}").splitlines():
        match = re.match(r"^(\S+) v(\S+)", line)
        if not match:
            raise SystemExit("Unrecognized Cargo graph row")
        selected.add(match.groups())
    rows = []
    if {"zed-scap", "scap", "windows-capture"} & {n for n, _ in selected}:
        raise SystemExit("Screen-capture dependency selected unexpectedly")
    for name, version in sorted(selected):
        p = metadata[(name,version)]
        lock = locked[(name,version)]
        license_ = p.get("license")
        row = {"name":name,"version":version,"license":license_}
        if p["source"] is None:
            if name not in LOCAL or license_ != "Apache-2.0":
                raise SystemExit(f"Unexpected workspace package: {name}")
            row["source"] = "workspace"
        else:
            if p["source"] != REGISTRY or lock.get("source") != REGISTRY or not re.fullmatch(r"[a-f0-9]{64}",lock.get("checksum","")):
                raise SystemExit(f"Unapproved registry/source/checksum: {name}")
            row["source"] = "crates.io"
            row["checksum"] = lock["checksum"]
            if name in PINS and (version != "0.3.0" or row["checksum"] != PINS[name]):
                raise SystemExit(f"GPUI pin mismatch: {name}")
            if name in SYNTAX_PINS and (version, row["checksum"]) != SYNTAX_PINS[name]:
                raise SystemExit(f"Previously reviewed Rust syntax pin mismatch: {name}")
            choice = EXCEPTIONS.get((name,version))
            if choice:
                if license_ != choice[0]:
                    raise SystemExit(f"License changed: {name}")
                row["review"] = choice[1]
            elif license_ not in PERMISSIVE_DECLARATIONS:
                raise SystemExit(f"Unreviewed license: {name} {version}: {license_}")
        rows.append(row)
    if not PINS.keys() <= {r["name"] for r in rows}:
        raise SystemExit("Both exact GPUI packages must be selected")
    if not SYNTAX_PINS.keys() <= {r["name"] for r in rows}:
        raise SystemExit("All reviewed Rust syntax packages must be selected")
    return {"target":TARGET,"lock_sha256":hashlib.sha256(lock_bytes).hexdigest(),
            "notice":"Reviewed private native build; not distribution or GPU/device acceptance.",
            "packages":rows}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--record",action="store_true",help="Explicitly record reviewed graph; never used by CI")
    args = parser.parse_args()
    data = inventory()
    if args.record:
        REVIEWED.write_text(json.dumps(data,indent=2,sort_keys=True)+"\n",encoding="utf-8")
    elif json.loads(REVIEWED.read_text(encoding="utf-8")) != data:
        raise SystemExit("Desktop graph changed; review before building")
    print("PASS reviewed exact native Linux desktop graph", len(data["packages"]), "packages", data["lock_sha256"])
    print("Selected license declarations:", dict(Counter(row["license"] for row in data["packages"])))


if __name__ == "__main__":
    main()
