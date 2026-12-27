#!/usr/bin/env python3
"""Repeated fresh native processes; synthetic fixtures only, no artifacts/upload."""
import argparse
import json
import math
import re
import statistics
import subprocess
import time

READY = re.compile(r"AXON_BENCH_READY app_to_editable_us=(\d+)")
RESULT = re.compile(r"AXON_BENCH_RESULT app_to_editable_us=(\d+) open_to_paint_us=(\d+) unicode_bytes=(\d+) key_to_paint_us=(\[.*\])")

def stats(samples):
    values = sorted(samples)
    return {"n": len(values), "p50_ms": round(statistics.median(values) / 1000, 3),
            "p95_ms": round(values[math.ceil(.95 * len(values)) - 1] / 1000, 3),
            "max_ms": round(values[-1] / 1000, 3)}

def run(binary):
    started = time.perf_counter_ns()
    proc = subprocess.Popen(["timeout", "45s", binary, "--benchmark"], stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True, bufsize=1)
    ready = None
    result = None
    tail = []
    assert proc.stdout is not None
    for line in proc.stdout:
        tail.append(line.rstrip())
        tail = tail[-20:]
        if match := READY.search(line):
            if ready is not None:
                raise RuntimeError("duplicate ready marker")
            ready = ((time.perf_counter_ns() - started) // 1000, int(match[1]))
        if match := RESULT.search(line):
            if result is not None:
                raise RuntimeError("duplicate result marker")
            result = (int(match[1]), int(match[2]), int(match[3]), json.loads(match[4]))
    code = proc.wait()
    if code or ready is None or result is None:
        raise RuntimeError(f"benchmark process returned {code}: {tail}")
    app, op, size, keys = result
    if app != ready[1] or app <= 0 or op <= 0 or not (250_000 <= size <= 262_144) or len(keys) != 40 or not all(isinstance(k, int) and k > 0 for k in keys):
        raise RuntimeError("invalid benchmark result")
    return {"spawn_to_ready_us": ready[0], "app_to_editable_us": app,
            "open_to_paint_us": op, "unicode_bytes": size, "key_to_paint_us": keys}

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary")
    parser.add_argument("--launches", type=int, default=20)
    args = parser.parse_args()
    if not 1 <= args.launches <= 30:
        parser.error("1–30 launches")
    results = []
    for i in range(args.launches):
        result = run(args.binary)
        results.append(result)
        print(f"launch {i + 1}/{args.launches}: {result}", flush=True)
    sizes = {r["unicode_bytes"] for r in results}
    if len(sizes) != 1:
        raise RuntimeError("fixture sizes changed")
    summary = {"launches": len(results), "unicode_bytes": sizes.pop(),
               "spawn_to_ready": stats([r["spawn_to_ready_us"] for r in results]),
               "app_to_editable": stats([r["app_to_editable_us"] for r in results]),
               "unicode_open_to_first_paint": stats([r["open_to_paint_us"] for r in results]),
               "key_to_paint": stats([k for r in results for k in r["key_to_paint_us"]]),
               "scope": "same-host sequential fresh processes, software Vulkan Xvfb, release build; OS cache not flushed, no physical GPU or cross-framework comparison"}
    print("AXON_DESKTOP_BASELINE " + json.dumps(summary), flush=True)

if __name__ == "__main__":
    main()
