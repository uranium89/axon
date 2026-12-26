"""Measure fresh Linux axon-cli processes to first complete PTY frame (Python 3.11+)."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import select
import statistics
import subprocess
import tempfile
import termios
import time

LINE = "AXON15 界Ａ e\u0301 👩🏽‍💻 🇻🇳 🦀 END15\n".encode()
END = b"\x1b[?25h\x1b[1;1H"  # Crossterm shows and positions the cursor after draw.


def validate(data):
    frame, end, _ = data.partition(END)
    body, status, footer = frame.partition(b"\x1b[24;1H")
    # Ratatui skips blank cells using cursor movement, including after wide text.
    cells = re.sub(rb"\x1b\[[0-9;]*[Hm]", b"", body).replace(b" ", b"")
    row = LINE.rstrip().replace(b" ", b"")
    if not end or not status or b"fixture.txt | r0 | L1" not in footer or cells.count(row) != 23:
        raise ValueError("incomplete or unexpected first frame")


def sample(binary, fixture):
    master, slave = os.openpty()
    try:
        termios.tcsetwinsize(slave, (24, 80))
        env = dict(os.environ, TERM="xterm-256color")
        data = bytearray()
        start = time.perf_counter_ns()
        process = subprocess.Popen([binary, fixture], stdin=slave, stdout=slave,
                                   stderr=slave, env=env)
        try:
            while END not in data:
                remaining = 5 - (time.perf_counter_ns() - start) / 1e9
                if remaining <= 0 or not select.select([master], [], [], remaining)[0]:
                    raise TimeoutError("no complete frame within five seconds")
                data.extend(os.read(master, 65536))
                observed = time.perf_counter_ns()
                if len(data) > 65536:
                    raise ValueError("unexpected output volume before frame")
            validate(data)
            os.write(master, b"\x11")  # Ctrl+Q
            if process.wait(timeout=5):
                raise RuntimeError(f"axon-cli exited with {process.returncode}")
            return observed - start
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
    finally:
        os.close(master)
        os.close(slave)


def summary(values):
    ordered = sorted(values)
    return {
        "min": ordered[0], "max": ordered[-1],
        "stdev": round(statistics.pstdev(values), 6),
        **{f"p{p}": ordered[math.ceil(len(values) * p / 100) - 1] for p in (50, 95, 99)},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--samples", type=int, default=50)
    parser.add_argument("--binary", type=Path, default=Path("target/release/axon-cli"))
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("use at least one sample")
    payload = LINE * math.ceil(2**20 / len(LINE))
    with tempfile.TemporaryDirectory() as directory:
        fixture = Path(directory) / "fixture.txt"
        fixture.write_bytes(payload)
        times = [sample(args.binary, fixture) for _ in range(args.samples)]
        if fixture.read_bytes() != payload:
            raise ValueError("fixture changed")
    print(json.dumps({
        "fixture_bytes": len(payload),
        "fixture_sha256": hashlib.sha256(payload).hexdigest(),
        "samples": len(times), "elapsed_ns": times,
        "summary_ms": summary([t / 1e6 for t in times]),
    }, indent=2))


if __name__ == "__main__":
    main()
