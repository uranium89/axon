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
        print("PASS extracted binary: help, version, argument error, missing file")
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
    target = ROOT / "target"
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "axon-cli",
                    "--target", host, "--target-dir", target], cwd=ROOT, check=True)
    binary = (target / host / "release" / ("axon-cli.exe" if os.name == "nt" else "axon-cli")).read_bytes()
    files = {EXE: binary, "LICENSE": (ROOT / "LICENSE").read_bytes(),
             "PILOT.md": (ROOT / "docs/terminal-pilot.md").read_bytes(),
             "lsp-client.md": (ROOT / "docs/lsp-client.md").read_bytes()}
    metadata = dict(commit=source, target=host, rustc=rust, profile="release",
                    lock_sha256=digest((ROOT / "Cargo.lock").read_bytes()),
                    sha256={name: digest(data) for name, data in files.items()})
    files["BUILD.json"] = (json.dumps(metadata, sort_keys=True, indent=2) + "\n").encode()
    OUT.mkdir(parents=True, exist_ok=True)
    path = OUT / f"axon-{host}-{source}.zip"
    archive(path, files)
    checksum = f"{digest(path.read_bytes())}  {path.name}\n"
    sidecar = path.with_suffix(".zip.sha256")
    sidecar.write_bytes(checksum.encode())
    smoke(verify(path, sidecar.read_bytes().decode(), files))
    print(checksum, end="")
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
            summary.write(f"### Private pilot · {host}\n\nVerified extracted CLI smoke")
            if sys.platform == "linux":
                summary.write(" and Linux PTY edit, dirty quit, save and restore")
            summary.write(f".\n\n    {checksum}\n")


if __name__ == "__main__":
    main()
