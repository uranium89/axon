"""Interleave two locked Linux release builds. See docs/benchmarks/startup-pair.md."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import select
import subprocess
import tempfile
import termios
import time

from tui_startup import END, LINE, sample, summary, validate

# One-based terminal columns after each grapheme of LINE (excluding newline).
COLUMNS = [2, 3, 4, 5, 6, 7, 8, 10, 12, 13, 14, 15, 17, 18, 20, 21, 23, 24, 25, 26, 27, 28, 29]


def order(pairs):
    return ["AB" if i % 2 == 0 else "BA" for i in range(pairs)]


def observe(master, marker):
    data = bytearray()
    deadline = time.monotonic() + 5
    while marker not in data:
        if len(data) > 65536 or not select.select([master], [], [], max(0, deadline - time.monotonic()))[0]:
            raise TimeoutError(f"missing {marker!r}")
        data.extend(os.read(master, 65536))
    return time.perf_counter_ns(), time.time_ns(), data


def trace(binary, fixture, phases=False):
    master, slave = os.openpty()
    try:
        termios.tcsetwinsize(slave, (24, 80))
        env = dict(os.environ, TERM="xterm-256color")
        proc = subprocess.Popen([binary, fixture], stdin=slave, stdout=slave,
                                stderr=subprocess.PIPE if phases else slave, env=env)
        try:
            _, wall, data = observe(master, END)
            validate(data)
            values = []
            if not phases:
                for col in COLUMNS:
                    start = time.perf_counter_ns()
                    os.write(master, b"\x1b[C")
                    end, _, _ = observe(master, f"\x1b[?25h\x1b[1;{col}H".encode())
                    values.append(end - start)
            os.write(master, b"\x11")
            if proc.wait(timeout=5):
                raise RuntimeError("editor exit failed")
            if phases:
                with proc.stderr as stream:
                    stamps = list(map(int, stream.read().split()))
                if len(stamps) != 5 or stamps != sorted(stamps):
                    raise ValueError(f"invalid child timestamps {stamps}")
                values = [b - a for a, b in zip(stamps, stamps[1:] + [wall])]
            return values
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    finally:
        os.close(master)
        os.close(slave)


def summarize(rows):
    result = {}
    for name in "AB":
        selected = [values for label, values in rows if label == name]
        result[name] = [summary([n / 1e6 for n in column]) for column in zip(*selected, strict=True)]
    return result


def snapshot():
    return dict(utc=time.strftime("%FT%TZ", time.gmtime()), loadavg=os.getloadavg(),
                cpu_stat=Path("/sys/fs/cgroup/cpu.stat").read_text().splitlines())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("roots", nargs=2, type=Path, help="baseline and candidate checkout")
    parser.add_argument("--mode", choices=["startup", "cursor", "phases"], default="startup")
    parser.add_argument("--pairs", type=int, default=60)
    args = parser.parse_args()
    if args.pairs <= 0 or args.pairs % 2:
        parser.error("use a positive even number of pairs")
    binaries = {}
    info = {}
    for label, root in zip("AB", args.roots):
        target = "target/probe" if args.mode == "phases" else "target"
        binary = root / target / "release/axon-cli"
        binaries[label] = binary.resolve()
        info[label] = dict(
            rev=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip(),
            lock_sha256=hashlib.sha256((root / "Cargo.lock").read_bytes()).hexdigest(),
            exe_sha256=hashlib.sha256(binary.read_bytes()).hexdigest())
    payload = LINE * math.ceil(2**20 / len(LINE))
    rows = []
    with tempfile.TemporaryDirectory() as tmp:
        fixture = Path(tmp) / "fixture.txt"
        fixture.write_bytes(payload)
        before = snapshot()
        for pair in order(args.pairs):
            for label in pair:
                if args.mode == "startup":
                    values = [sample(binaries[label], fixture)]
                else:
                    values = trace(binaries[label], fixture, args.mode == "phases")
                rows.append((label, values))
        after = snapshot()
        if fixture.read_bytes() != payload:
            raise ValueError("fixture changed")
    cpu = next(line.split(":")[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
               if line.startswith("model name"))
    report = dict(mode=args.mode, binaries=info, fixture_sha256=hashlib.sha256(payload).hexdigest(),
                  fixture_bytes=len(payload), cpu=cpu, kernel=platform.release(),
                  python=platform.python_version(), architecture=platform.machine(),
                  rustc=subprocess.check_output(["rustc", "-V"], text=True).strip(),
                  cargo=subprocess.check_output(["cargo", "-V"], text=True).strip(),
                  cpu_max=Path("/sys/fs/cgroup/cpu.max").read_text().strip(),
                  memory_max=Path("/sys/fs/cgroup/memory.max").read_text().strip(),
                  before=before, after=after, summary_ms=summarize(rows))
    if args.mode == "cursor":
        report["columns"] = COLUMNS
        report["pooled_ms"] = {name: summary([n / 1e6 for k, v in rows if name == k for n in v])
                               for name in "AB"}
    # Keep one launch per line for review.
    print(json.dumps(report, indent=2)[:-2] + ',\n  "runs_ns": [')
    print(",\n".join("    " + json.dumps(row) for row in rows))
    print("  ]\n}")


if __name__ == "__main__":
    main()
