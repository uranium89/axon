"""Build and exercise a private native pilot ZIP. Python 3.11+, standard library."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
import zipfile

import sbom

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "target" / "pilot"
EXE = "axon.exe" if os.name == "nt" else "axon"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def output(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def archive(path, files):
    with zipfile.ZipFile(path, "w") as bundle:
        for name, data in sorted(files.items()):
            entry = zipfile.ZipInfo(name)  # fixed 1980 timestamp, stored without compression
            entry.create_system = 3
            entry.external_attr = (0o100755 if name == EXE else 0o100644) << 16
            bundle.writestr(entry, data)


def verify_manifest(files):
    """Check the embedded member manifest independently of ZIP sidecar."""
    require("BUILD.json" in files, "missing BUILD.json")
    require({EXE, "LICENSE", "THIRD_PARTY_NOTICES.txt", "SBOM.spdx.json"}.issubset(files), "missing required members")
    meta = json.loads(files["BUILD.json"])
    require(isinstance(meta, dict), "invalid BUILD.json")
    expected = {name: digest(data) for name, data in files.items() if name != "BUILD.json"}
    require(meta.get("sha256") == expected, "BUILD.json member hash mismatch")
    require(meta.get("profile") == "release", "wrong build profile")
    for key, length in [("commit", 40), ("lock_sha256", 64), ("checkout_lock_sha256", 64)]:
        value = meta.get(key)
        require(isinstance(value, str) and len(value) == length
                and all(ch in "0123456789abcdef" for ch in value), f"invalid {key}")
    require(isinstance(meta.get("target"), str) and meta["target"], "missing target")
    doc = json.loads(files["SBOM.spdx.json"])
    require(isinstance(doc, dict) and doc.get("spdxVersion") == "SPDX-2.3", "invalid packaged SBOM")
    namespace = doc.get("documentNamespace")
    require(isinstance(namespace, str) and meta.get("sbom_namespace") == namespace
            and f"/{meta['target']}/" in namespace
            and meta["lock_sha256"] in doc.get("comment", ""), "SBOM target/lock identity mismatch")
    return meta


def verify(path, checksum, files):
    require(checksum == f"{digest(path.read_bytes())}  {path.name}\n", "bad SHA-256")
    with zipfile.ZipFile(path) as bundle:
        require(bundle.namelist() == sorted(files), "unexpected archive entries")
        for name, expected in files.items():
            require(bundle.read(name) == expected, f"wrong contents for {name}")
        return bundle.read(EXE)


def smoke(binary):
    with tempfile.TemporaryDirectory(prefix="axon pilot ") as tmp:
        exe = Path(tmp) / EXE
        exe.write_bytes(binary)
        exe.chmod(0o755)
        for args, code, message in [
            (["--help"], 0, b"Usage: axon"),
            (["--version"], 0, b"axon "),
            ([], 2, b"missing document path"),
            (["--readonly", "missing file.rs"], 1, b"failed to open"),
        ]:
            run = subprocess.run([exe, *args], cwd=tmp, capture_output=True, timeout=10)
            stream = run.stderr if code else run.stdout
            require(run.returncode == code and message in stream and b"\x1b" not in stream,
                    f"CLI smoke failed for {args}: {run!r}")
        unsupported = Path(tmp) / "invalid.txt"
        unsupported.write_bytes(b"\xff")
        binary_file = Path(tmp) / "binary.txt"
        binary_file.write_bytes(b"\x00")
        for file, message in [(unsupported, b"not valid UTF-8"), (binary_file, b"appears to be binary")]:
            run = subprocess.run([exe, file], cwd=tmp, capture_output=True, timeout=10)
            require(run.returncode == 1 and message in run.stderr and b"\x1b" not in run.stdout,
                    f"CLI input refusal failed for {file.name}")
        env = dict(os.environ, AXON_KEY_SAVE="Ctrl+W", AXON_KEY_QUIT="F6", AXON_MODAL_NAV="1")
        help_run = subprocess.run([exe, "--help"], cwd=tmp, env=env, capture_output=True, timeout=10)
        require(help_run.returncode == 0 and all(x in help_run.stdout for x in [b"Ctrl+W", b"Ctrl+Q", b"[NAV]"])
                and b"Ctrl+S" not in help_run.stdout, "extracted active help")
        print("PASS extracted binary: help/remap, version, argument error, missing/invalid/binary file")
        if sys.platform == "linux":
            from pilot_pty import exercise
            exercise(exe)


def main():
    source = output("git", "rev-parse", "HEAD")
    require(not output("git", "status", "--porcelain"), "commit or isolate local changes first")
    rust = output("rustc", "-vV")
    pin = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
    require(f"release: {pin}" in rust.splitlines(), "wrong Rust toolchain")
    host = next(line.split()[1] for line in rust.splitlines() if line.startswith("host: "))
    # The canonical Git blob is platform independent. Windows checkout may
    # translate LF to CRLF, so separately identify the actual on-disk input
    # and ensure it is semantically the same locked package graph.
    lock_git = subprocess.check_output(["git", "cat-file", "blob", "HEAD:Cargo.lock"], cwd=ROOT)
    lock_checkout = (ROOT / "Cargo.lock").read_bytes()
    require(tomllib.loads(lock_git.decode("utf-8")) == tomllib.loads(lock_checkout.decode("utf-8")),
            "checkout Cargo.lock differs semantically from commit")
    target = ROOT / "target"
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "axon-cli",
                    "--target", host, "--target-dir", target], cwd=ROOT, check=True)
    binary = (target / host / "release" / ("axon-cli.exe" if os.name == "nt" else "axon-cli")).read_bytes()
    files = {EXE: binary, "LICENSE": (ROOT / "LICENSE").read_bytes(),
             "THIRD_PARTY_NOTICES.txt": (ROOT / "THIRD_PARTY_NOTICES.txt").read_bytes(),
             "SBOM.spdx.json": sbom.emit("axon-cli", host, expected_lock_hash=digest(lock_git)),
             "PILOT.md": (ROOT / "docs/terminal-pilot.md").read_bytes(),
             "lsp-client.md": (ROOT / "docs/lsp-client.md").read_bytes(),
             "recovery-journal.md": (ROOT / "docs/recovery-journal.md").read_bytes()}
    metadata = dict(commit=source, target=host, rustc=rust, profile="release",
                    lock_sha256=digest(lock_git),
                    checkout_lock_sha256=digest(lock_checkout),
                    sbom_namespace=json.loads(files["SBOM.spdx.json"])["documentNamespace"],
                    sha256={name: digest(data) for name, data in files.items()})
    files["BUILD.json"] = (json.dumps(metadata, sort_keys=True, indent=2) + "\n").encode()
    OUT.mkdir(parents=True, exist_ok=True)
    path = OUT / f"axon-{host}-{source}.zip"
    archive(path, files)
    checksum = f"{digest(path.read_bytes())}  {path.name}\n"
    sidecar = path.with_suffix(".zip.sha256")
    sidecar.write_bytes(checksum.encode())
    binary_verified = verify(path, sidecar.read_bytes().decode(), files)
    with zipfile.ZipFile(path) as bundle:
        verified_metadata = verify_manifest({name: bundle.read(name) for name in bundle.namelist()})
    require(verified_metadata["commit"] == source and verified_metadata["target"] == host
            and verified_metadata["lock_sha256"] == metadata["lock_sha256"]
            and verified_metadata["checkout_lock_sha256"] == metadata["checkout_lock_sha256"],
            "embedded source/target/lock provenance mismatch")
    smoke(binary_verified)
    print(f"PASS archive BUILD.json, exact commit/target/lock and {len(files)-1} member hashes including notices")
    print(f"lock_sha256={metadata['lock_sha256']}")
    print(f"checkout_lock_sha256={metadata['checkout_lock_sha256']}")
    print(checksum, end="")
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
            summary.write(f"### Private pilot · {host}\n\nVerified extracted CLI smoke")
            if sys.platform == "linux":
                summary.write(" and Linux PTY edit, dirty quit, save and restore")
            summary.write(f".\n\n    {checksum}\n")


if __name__ == "__main__":
    main()
