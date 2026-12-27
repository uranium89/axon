#!/usr/bin/env python3
"""Actual owner terminal copy export, synthetic data only.

Run on Linux with already-built trusted preview executable and WASM. Never
log PTY traffic: it contains ephemeral synthetic one-use tickets.
"""
import hashlib
import os
import pathlib
import pty
import re
import select
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request


class GateFailure(Exception):
    """Contains only a fixed test stage, never peer data."""


def require(condition, stage):
    if not condition:
        raise GateFailure(stage)


def main():
    if len(sys.argv) != 3:
        raise RuntimeError("expected executable and trusted WASM paths")
    exe, wasm = map(lambda value: str(pathlib.Path(value).resolve()), sys.argv[1:])
    original = "\ufefffixture\r\n界🦀".encode()
    with tempfile.TemporaryDirectory(prefix="axon-owner-pty-") as folder:
        root = pathlib.Path(folder)
        src, dst = root / "source.txt", root / "copy.txt"
        src.write_bytes(original)
        args = [exe, wasm, "--file", str(root), src.name, dst.name]
        refused = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, timeout=8)
        require(refused.returncode != 0 and b"private interactive terminal" in refused.stderr,
                "non-TTY denial")
        master, slave = pty.openpty()
        try:
            proc = subprocess.Popen(args, stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        finally:
            os.close(slave)
        received = b""

        def until(marker):
            nonlocal received
            end = time.monotonic() + 8
            while marker not in received:
                require(time.monotonic() < end and len(received) < 16384, "PTY response bound")
                if select.select([master], [], [], 0.1)[0]:
                    received += os.read(master, 4096)
            boundary = received.index(marker) + len(marker)
            result, received = received[:boundary], received[boundary:]
            return result

        def command(text, marker):
            os.write(master, text + b"\n")
            return until(marker)

        try:
            startup = until(b"One-use ticket (paste only into this local page): ")
            match = re.search(rb"http://127\.0\.0\.1:[0-9]+", startup)
            require(match is not None, "loopback owner URL")
            url = match.group(0).decode()
            first = until(b"\n").strip()
            require(re.fullmatch(rb"[a-f0-9]{64}", first) is not None, "owner ticket format")
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            with opener.open(url, timeout=5) as page:
                html = page.read(65536)
                require(page.status == 200 and b"Owner-selected document" in html
                        and first not in html and original not in html and b"source.txt" not in html,
                        "owner page does not embed source or secret")
            command(b"confirm", b"Export refused: NoReview.")
            require(not dst.exists(), "no implicit copy")
            review = command(b"review", b"Unsent browser draft is NOT included.")
            require(b"Confirmed revision 0" in review and hashlib.sha256(original).hexdigest().encode() in review,
                    "exact review digest")
            require(not dst.exists(), "review does not write")
            command(b"cancel", b"Review cancelled.")
            command(b"confirm", b"Export refused: NoReview.")
            command(b"review", b"Unsent browser draft is NOT included.")
            command(b"", b"One-use ticket (paste only into this local page): ")
            second = until(b"\n").strip()
            require(first != second and re.fullmatch(rb"[a-f0-9]{64}", second) is not None,
                    "fresh ticket")
            command(b"confirm", b"Export refused: NoReview.")
            require(not dst.exists(), "rotation invalidates review")
            command(b"review", b"Unsent browser draft is NOT included.")
            command(b"confirm", b"Source unchanged.")
            require(dst.read_bytes() == original and src.read_bytes() == original
                    and dst.stat().st_mode & 0o077 == 0, "exact private copy including BOM/CRLF")
            command(b"review", b"Unsent browser draft is NOT included.")
            command(b"confirm", b"Export refused: Storage(Exists).")
            require(dst.read_bytes() == original and src.read_bytes() == original, "no clobber")
            command(b"quit", b"Preview stopped;")
            require(proc.wait(timeout=5) == 0, "owner quit")
            port = int(url.rsplit(":", 1)[1])
            try:
                connection = socket.create_connection(("127.0.0.1", port), timeout=0.5)
            except OSError:
                pass
            else:
                connection.close()
                raise RuntimeError("listener still running")
            print("PASS: owner executable PTY review/cancel/rotation/confirm exact private BOM/CRLF copy, no clobber, listener stopped")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
            os.close(master)


if __name__ == "__main__":
    try:
        main()
    except GateFailure as error:
        print("FAIL: owner preview PTY gate: " + str(error), file=sys.stderr)
        sys.exit(1)
    except Exception:
        # Fixed diagnostic: no exception, PTY bytes, paths, or secret echoed.
        print("FAIL: owner preview PTY gate", file=sys.stderr)
        sys.exit(1)
