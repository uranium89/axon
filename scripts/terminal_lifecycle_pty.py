"""Real Linux PTY lifecycle and resize gate; all files and errors synthetic."""
import os
from pathlib import Path
import select
import signal
import sys
import tempfile
import termios
import time

from isolation.tui_pty import Screen
from recovery_pty import Terminal, require

ALT = (b"\x1b[?1049h", b"\x1b[?1049l")
PASTE = (b"\x1b[?2004h", b"\x1b[?2004l")
CURSOR = (b"\x1b[?25l", b"\x1b[?25h")


def capture(executable, root, args, expected):
    with Terminal(executable, root, args) as t:
        deadline = time.monotonic() + 10
        while t.proc.poll() is None or select.select([t.master], [], [], 0)[0]:
            require(time.monotonic() < deadline, "probe exited promptly")
            if select.select([t.master], [], [], 0.1)[0]:
                data = os.read(t.master, 65536)
                if not data:
                    break
                t.raw.extend(data)
        t.graceful(expected)
        return bytes(t.raw)


def restored(raw, pairs):
    for enter, leave in pairs:
        require(enter in raw and leave in raw and raw.index(enter) < raw.rindex(leave),
                "real inverse escape after enter: " + repr((enter, leave)))


def resize(t, rows, cols, marker):
    termios.tcsetwinsize(t.slave, (rows, cols))
    t.screen = Screen(rows, cols)
    t.raw.clear()
    os.kill(t.proc.pid, signal.SIGWINCH)
    t.until(lambda s,r: marker in s and "Ctrl+Q" in s, "actual resized frame")


def run(binary, probe):
    with tempfile.TemporaryDirectory(prefix="axon-terminal-lifecycle-") as d:
        root = Path(d)
        for mode, code, pairs, marker in [
            ("normal", 0, [ALT, PASTE, CURSOR], b""),
            ("io-error", 1, [ALT, PASTE, CURSOR], b"synthetic viewer I/O return"),
            ("panic", 101, [ALT, PASTE, CURSOR], b"synthetic viewer panic unwind"),
            ("partial-alt", 1, [ALT], b"injected flush"),
            ("partial-paste", 1, [ALT, PASTE], b"injected flush"),
            ("partial-cursor", 1, [ALT, PASTE, CURSOR], b"injected flush"),
            ("restore-retry", 1, [ALT, PASTE, CURSOR], b"synthetic restoration error"),
        ]:
            raw = capture(probe, root, (mode,), code)
            require(marker in raw, "expected probe outcome: " + mode)
            restored(raw, pairs)
            if mode == "restore-retry":
                require(raw.count(CURSOR[1]) >= 2, "Drop retried failed cursor restore")
            print("PASS real control sequences and termios: " + mode, flush=True)

        invalid = root/"invalid.txt"
        invalid.write_bytes(b"\xff")
        binary_input = root/"binary.txt"
        binary_input.write_bytes(b"\x00")
        for path, message in [
            (root/"missing.txt", b"file not found"),
            (invalid, b"not valid UTF-8"),
            (binary_input, b"appears to be binary"),
        ]:
            raw = capture(binary, root, (path,), 1)
            require(message in raw and ALT[0] not in raw and PASTE[0] not in raw
                    and CURSOR[0] not in raw, "actionable error before raw terminal: " + path.name)
        if os.geteuid() != 0:
            denied = root/"denied.txt"
            denied.write_text("synthetic")
            denied.chmod(0)
            try:
                raw = capture(binary, root, (denied,), 1)
                require(b"permission denied" in raw and ALT[0] not in raw
                        and PASTE[0] not in raw and CURSOR[0] not in raw,
                        "permission error before raw mode")
            finally:
                denied.chmod(0o600)
            print("PASS actual permission-denied open before raw mode", flush=True)
        else:
            print("SKIP permission denial: root can read mode-000 fixture", flush=True)
        print("PASS actual missing, invalid and binary open errors before raw mode", flush=True)

        doc = root/"resize.txt"
        original = "KEEP界\r\nsecond\r\n".encode()
        doc.write_bytes(original)
        with Terminal(binary, root, (doc,)) as t:
            t.until(lambda s,r: "KEEP界" in s and "Ctrl+Q" in s, "initial frame")
            initial = bytes(t.raw)
            t.key(b"X")
            t.until(lambda s,r: "XKEEP界" in s, "first edit")
            resize(t, 12, 65, "XKEEP界")
            t.key(b"Y")
            t.until(lambda s,r: "XYKEEP界" in s, "caret preserved when smaller")
            resize(t, 36, 120, "XYKEEP界")
            require(doc.read_bytes()==original, "resize did not save edits")
            t.key(b"\x11")
            t.until(lambda s,r: "Unsaved:" in s and "[D]iscard" in s, "dirty quit after resize")
            t.key(b"\x1b")
            t.until(lambda s,r: "Quit cancelled" in s and "XYKEEP界" in s, "cancel retains edits")
            t.key(b"\x13")
            t.until(lambda s,r: "Saved" in s and doc.read_bytes()==b"XY"+original, "exact save")
            t.key(b"\x11")
            t.until(lambda s,r: ALT[1].decode() in r and PASTE[1].decode() in r
                    and CURSOR[1].decode() in r, "actual exit control sequences")
            t.graceful()
            restored(initial+bytes(t.raw), [ALT, PASTE, CURSOR])
        require(doc.read_bytes()==b"XY"+original, "saved UTF-8/CRLF exact")
        print("PASS actual resize, caret/dirty retention, save and normal terminal restore", flush=True)


if __name__ == "__main__":
    require(sys.platform.startswith("linux"), "Linux only")
    run(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
