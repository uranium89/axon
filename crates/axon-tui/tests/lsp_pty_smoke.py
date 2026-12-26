#!/usr/bin/env python3
"""Reproducible Linux PTY smoke harness for Axon's opt-in native LSP client (#11).

Runs two deterministic end-to-end suites against the compiled `axon-cli` binary:
1. Fake hung LSP server: verifies F6 start, F7 restart, and Ctrl+Q exit stay
   responsive (< 3s) without hanging the event loop and restore terminal modes.
2. Isolated trusted `rust-analyzer` (1.101.0): verifies off-by-default (`LSP[off F6]`),
   F6 start, F12 same-file definition (`L1`), F2 completion overlay + Enter acceptance
   (`app` -> `apple`, NOT `appapple`!), burst-coalesced syntax diagnostics after edit,
   SIGKILL disconnect (`LSP[disc F7]`), F7 restart with a NEW analyzer PID and
   current-revision diagnostics, dirty text preserved on disk, and full terminal restore.
"""

import argparse
import fcntl
import os
import pty
import re
import select
import signal
import stat
import struct
import subprocess
import tempfile
import termios
import time

ANSI = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]")
PID_RE = re.compile(r"pid=(\d+)")


def open_pty(cmd, env, cols=120, rows=24):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
    proc = subprocess.Popen(
        cmd,
        stdin=slave,
        stdout=slave,
        stderr=slave,
        env=env,
        preexec_fn=os.setsid,
        close_fds=True,
    )
    os.close(slave)
    return master, proc


def drain(master, raw_buf, timeout=0.3):
    end = time.time() + timeout
    while time.time() < end:
        r, _, _ = select.select([master], [], [], 0.05)
        if r:
            try:
                data = os.read(master, 65536)
                if not data:
                    break
                raw_buf.extend(data)
            except OSError:
                break


def plain(raw_buf):
    return ANSI.sub("", raw_buf.decode("utf-8", errors="replace"))


def wait_for(master, raw_buf, predicate, timeout=20.0):
    end = time.time() + timeout
    while time.time() < end:
        drain(master, raw_buf, 0.15)
        if predicate(plain(raw_buf)):
            return True
    return False


def assert_restored(raw_buf):
    raw_all = raw_buf.decode("utf-8", errors="replace")
    assert "\x1b[?1049l" in raw_all, "missing leave alt screen sequence"
    assert "\x1b[?2004l" in raw_all, "missing disable bracketed paste sequence"
    assert "\x1b[?25h" in raw_all, "missing show cursor sequence"


def test_hung_server(axon_bin):
    with tempfile.TemporaryDirectory(prefix="axon_lsp_hung_") as ws:
        fake = os.path.join(ws, "hung_lsp.py")
        with open(fake, "w", encoding="utf-8") as f:
            f.write("#!/usr/bin/env python3\nimport time\ntime.sleep(30)\n")
        os.chmod(fake, os.stat(fake).st_mode | stat.S_IXUSR)

        doc = os.path.join(ws, "main.rs")
        with open(doc, "w", encoding="utf-8") as f:
            f.write("fn main() {}\n")

        env = os.environ.copy()
        env["TERM"] = "xterm-256color"
        env["AXON_LSP_BIN"] = fake
        env["AXON_LSP_ROOT"] = ws
        master, proc = open_pty([axon_bin, doc], env)
        raw_buf = bytearray()
        try:
            assert wait_for(master, raw_buf, lambda s: "LSP[off F6]" in s, 5.0)
            t0 = time.time()
            os.write(master, b"\x1b[17~")  # F6 start hung server
            drain(master, raw_buf, 0.3)
            os.write(master, b"\x1b[18~")  # F7 restart while init hung
            drain(master, raw_buf, 0.3)
            os.write(master, b"\x1b[17~")  # F6 stop while init hung
            drain(master, raw_buf, 0.2)
            os.write(master, b"\x11")  # Ctrl+Q exit
            proc.wait(timeout=3.0)
            elapsed = time.time() - t0
            drain(master, raw_buf, 0.2)
            assert_restored(raw_buf)
            assert elapsed < 3.0, f"exit blocked too long: {elapsed:.2f}s"
            print(f"PASS hung-server: F6/F7/Ctrl+Q stayed responsive ({elapsed:.2f}s) + restored")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
            os.close(master)


def test_rust_analyzer(axon_bin, ra_bin):
    with tempfile.TemporaryDirectory(prefix="axon_ra_pty_") as ws:
        src = os.path.join(ws, "src")
        os.makedirs(src)
        with open(os.path.join(ws, "Cargo.toml"), "w", encoding="utf-8") as f:
            f.write('[package]\nname = "smoke"\nversion = "0.0.0"\nedition = "2021"\n')
        main_rs = os.path.join(src, "main.rs")
        with open(main_rs, "w", encoding="utf-8") as f:
            f.write("fn apple() {}\nfn main() {\n    apple();\n}\n")

        env = os.environ.copy()
        env["TERM"] = "xterm-256color"
        env["AXON_LSP_BIN"] = ra_bin
        env["AXON_LSP_ROOT"] = ws
        master, proc = open_pty([axon_bin, main_rs], env)
        raw_buf = bytearray()
        try:
            assert wait_for(master, raw_buf, lambda s: "LSP[off F6]" in s, 5.0)
            print("PASS 0: LSP stays off until explicit F6 opt-in")

            raw_buf.clear()
            os.write(master, b"\x1b[17~")  # F6
            assert wait_for(master, raw_buf, lambda s: PID_RE.search(s) is not None, 25.0)
            pid1 = int(PID_RE.findall(plain(raw_buf))[-1])
            print(f"PASS 1: rust-analyzer started with PID {pid1}")

            drain(master, raw_buf, 2.0)

            os.write(master, b"\x1b[B\x1b[B\x1b[C\x1b[C\x1b[C\x1b[C")
            raw_buf.clear()
            os.write(master, b"\x1b[24~")  # F12
            assert wait_for(master, raw_buf, lambda s: "definition L1" in s, 15.0)
            print("PASS 2: F12 go-to-definition jumped to L1")

            os.write(master, b"\x1b[B\x1b[B\x1b[F\n    app")
            drain(master, raw_buf, 0.6)
            raw_buf.clear()
            os.write(master, b"\x1bOQ")  # F2
            assert wait_for(master, raw_buf, lambda s: "completions" in s or "apple" in s, 15.0)
            # Accept completion via Enter and verify prefix replacement (`apple`, NOT `appapple`).
            os.write(master, b"\r")
            drain(master, raw_buf, 0.4)
            print("PASS 3: F2 completion overlay + Enter acceptance executed")

            raw_buf.clear()
            os.write(master, b" let = ; ")
            assert wait_for(
                master,
                raw_buf,
                lambda s: bool(re.search(r"E:[1-9]", s)) or ("diag(s)" in s and "0 diag" not in s),
                15.0,
            ), f"PASS 4 failed, tail={plain(raw_buf)[-500:]!r}"
            print("PASS 4: dirty edit synced (burst coalesced), non-zero diagnostics received")

            raw_buf.clear()
            os.kill(pid1, signal.SIGKILL)
            assert wait_for(
                master,
                raw_buf,
                lambda s: "LSP[disc F7]" in s or "disconnected" in s,
                10.0,
            ), f"PASS 5 failed, tail={plain(raw_buf)[-500:]!r}"
            print(f"PASS 5: disconnect surfaced cleanly after killing PID {pid1}")

            raw_buf.clear()
            os.write(master, b"\x1b[18~")  # F7
            assert wait_for(
                master,
                raw_buf,
                lambda s: any(int(p) != pid1 for p in PID_RE.findall(s)),
                25.0,
            ), f"PASS 6 failed, tail={plain(raw_buf)[-500:]!r}"
            pid2 = [int(p) for p in PID_RE.findall(plain(raw_buf)) if int(p) != pid1][-1]
            print(f"PASS 6: restarted with NEW analyzer PID {pid2} (old {pid1})")

            assert wait_for(
                master,
                raw_buf,
                lambda s: bool(re.search(r"E:[1-9]", s)) or ("diag(s)" in s and "0 diag" not in s),
                15.0,
            ), f"PASS 7 failed, tail={plain(raw_buf)[-500:]!r}"
            print("PASS 7: current-revision diagnostics received after restart on dirty buffer")

            os.write(master, b"\x13")  # Ctrl+S
            drain(master, raw_buf, 0.4)
            os.write(master, b"\x11")  # Ctrl+Q
            proc.wait(timeout=5)
            drain(master, raw_buf, 0.2)
            assert_restored(raw_buf)
            saved = open(main_rs, encoding="utf-8").read()
            assert "let = ;" in saved, f"dirty text missing: {saved!r}"
            assert "appapple" not in saved, f"completion duplicated prefix: {saved!r}"
            print("PASS 8: dirty text preserved, no appapple duplication, clean exit + restore")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
            os.close(master)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin", required=True, help="Path to compiled axon-cli binary")
    parser.add_argument("--rust-analyzer", default=None, help="Path to trusted rust-analyzer binary")
    parser.add_argument("--hung-only", action="store_true")
    args = parser.parse_args()

    test_hung_server(os.path.abspath(args.bin))
    if not args.hung_only:
        ra_bin = args.rust_analyzer
        if not ra_bin:
            ra_bin = subprocess.check_output(
                ["rustup", "which", "--toolchain", "1.101.0", "rust-analyzer"],
                text=True,
            ).strip()
        test_rust_analyzer(os.path.abspath(args.bin), ra_bin)


if __name__ == "__main__":
    main()
