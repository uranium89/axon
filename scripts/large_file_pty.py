"""Linux release terminal large-file smoke, using generated data only."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from recovery_pty import Terminal, require

MIB = 1024 * 1024


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def timed_refusal(binary, path, expected):
    result = subprocess.run([str(binary), str(path)], capture_output=True,
                            timeout=10, text=True)
    require(result.returncode == 1 and expected in result.stderr,
            f"explicit limit refusal: {result.stderr!r}")
    require("\x1b[" not in result.stdout, "refused before terminal setup")


def run(binary):
    with tempfile.TemporaryDirectory(prefix="axon-large-pty-") as tmp:
        root = Path(tmp)
        source = root / "fixture.rs"
        # Exact 100 MiB, UTF-8 and CRLF; each repeated row is short.
        row = "LARGE // 界🦀 data 0123456789".encode() + b" " * 90 + b"\r\n"
        rows, tail = divmod(100 * MIB, len(row))
        with source.open("wb") as stream:
            while rows:
                count = min(rows, 8192)
                stream.write(row * count)
                rows -= count
            stream.write(b" " * tail)
        require(source.stat().st_size == 100 * MIB, "exact size")
        before = digest(source)
        begin = time.monotonic()
        with Terminal(binary, root, (source,)) as t:
            try:
                t.until(lambda s,r: "LARGE" in s and "Plain text" in s,
                        "real first frame and large-file mode", seconds=40)
            except Exception:
                print("first-frame diagnostic:", {"raw_bytes":len(t.raw),
                     "returncode":t.proc.poll(), "status":t.screen.text().splitlines()[-1]},
                      flush=True)
                raise
            first_ms = (time.monotonic()-begin)*1000
            memory = {}
            for line in Path(f"/proc/{t.proc.pid}/status").read_text().splitlines():
                if line.startswith(("VmRSS:", "VmHWM:")):
                    k, v = line.split(":", 1)
                    memory[k+"_KiB"] = int(v.split()[0])
            require(len(memory) == 2, "RSS measurements")
            begin = time.monotonic()
            t.key(b"X")
            t.until(lambda s,r: "XLARGE" in s, "real visible edit", seconds=10)
            edit_ms = (time.monotonic()-begin)*1000
            begin = time.monotonic()
            t.key(b"\x1a")
            t.until(lambda s,r: "XLARGE" not in s and "LARGE" in s, "one undo")
            undo_ms = (time.monotonic()-begin)*1000
            t.key(b"\x11")
            t.until(lambda s,r: "Unsaved:" in s and "[D]iscard" in s, "dirty quit")
            t.key(b"d")
            t.graceful()
        require(digest(source)==before, "original bytes unchanged")
        print(json.dumps({"bytes":source.stat().st_size,
                          "first_frame_ms":round(first_ms, 2),
                          "edit_ms":round(edit_ms, 2),
                          "undo_ms":round(undo_ms, 2), **memory}), flush=True)
        source.unlink()
        huge = root / "too-big.txt"
        with huge.open("wb") as stream:
            stream.truncate(128*MIB+1)
        timed_refusal(binary, huge, "exceeds configured limit 134217728 bytes")
        huge.unlink()
        long_line = root / "minified.txt"
        long_line.write_bytes(b"x"*(MIB+1))
        timed_refusal(binary, long_line, "line exceeds 1 MiB")
        long_line.unlink()
        small = root/"small.txt"
        small.write_text("KEEP visible", encoding="utf8")
        large = root/"picker-big.txt"
        with large.open("wb") as stream:
            stream.truncate(8*MIB+1)
        with Terminal(binary, root, (small,)) as t:
            t.until(lambda s,r: "KEEP visible" in s, "original session")
            t.key(b"\x10picker-big.txt")
            t.until(lambda s,r: "Open file" in s and "No matching files" in s and "1 oversized" in s,
                    "oversized excluded during bounded scan")
            t.key(b"\x1b")
            t.until(lambda s,r: "Open file" not in s and "KEEP visible" in s, "close picker")
            raced = root / "race.txt"
            raced.write_text("initially eligible", encoding="utf8")
            t.key(b"\x10race.txt")
            t.until(lambda s,r: "Open file" in s and "> race.txt" in s, "eligible selection")
            with raced.open("wb") as stream:
                stream.truncate(8*MIB+1)
            t.key(b"\r")
            t.until(lambda s,r: "picker limit 8 MiB" in s and "KEEP visible" in s,
                    "revalidate changed size, preserve current session")
            t.key(b"\x11")
            t.graceful()
        require(small.read_text()=="KEEP visible", "picker did not change source")
        print("PASS: actual 100 MiB edit/undo, unchanged source, terminal restore and explicit open limits",flush=True)


if __name__ == "__main__":
    require(sys.platform.startswith("linux"), "Linux only")
    run(Path(sys.argv[1]).resolve())
