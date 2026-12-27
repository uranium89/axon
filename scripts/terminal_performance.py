"""Repeated Linux actual terminal benchmark; fresh processes, cache uncontrolled.

Run the reviewed release binary. Generated UTF-8/CRLF fixture only, no disk
cache flushing, no artificial cold-SSD or GPU/IME claim.
"""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time

from recovery_pty import Terminal, require

MIB=1024*1024
ROW="BENCHROW // 界🦀 e\u0301 data 0123456789".encode()+b" "*80+b"\r\n"
MARKER="BENCHROW"
FRAME_END="\x1b[?25h\x1b[1;1H"
SIZES=(0,1,10,100)
METRICS=("first_frame_ms","edit_ms","undo_ms","rss_first_KiB","rss_idle_100ms_KiB","rss_after_undo_KiB","peak_through_undo_KiB")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream,"sha256").hexdigest()


def write_fixture(path,count):
    rows,tail=divmod(count,len(ROW))
    with path.open("wb") as stream:
        while rows:
            n=min(rows,8192)
            stream.write(ROW*n)
            rows-=n
        stream.write(b" "*tail)
    require(path.stat().st_size==count,"exact benchmark size")


def memory(pid):
    fields={}
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith(("VmRSS:","VmHWM:")):
            key,value=line.split(":",1)
            fields[key]=int(value.split()[0])
    require(set(fields)=={"VmRSS","VmHWM"},"real process RSS")
    return fields


def sample(binary,root,fixture,size):
    started=time.perf_counter_ns()
    with Terminal(binary,root,(fixture,)) as t:
        def ready(screen,raw):
            first=screen.splitlines()[0]
            return ("r0 | L1" in screen and "Ctrl+Q" in screen and FRAME_END in raw
                    and (first.startswith(MARKER) if size else not first.strip())
                    and ("Plain text" in screen if size>=MIB else True))
        t.until(ready,"complete first visible frame",seconds=40)
        first=(time.perf_counter_ns()-started)/1e6
        mem_first=memory(t.proc.pid)
        time.sleep(0.1)
        mem_idle=memory(t.proc.pid)
        started=time.perf_counter_ns()
        t.key(b"X")
        t.until(lambda s,r:s.splitlines()[0].startswith("X"+(MARKER if size else "")),
                "visible edit")
        edit=(time.perf_counter_ns()-started)/1e6
        started=time.perf_counter_ns()
        t.key(b"\x1a")
        t.until(lambda s,r:s.splitlines()[0].startswith(MARKER) if size else not s.splitlines()[0].strip(),
                "one undo restores initial frame")
        undo=(time.perf_counter_ns()-started)/1e6
        mem_end=memory(t.proc.pid)
        t.key(b"\x11")
        t.until(lambda s,r:"Unsaved:" in s and "[D]iscard" in s,"explicit dirty quit")
        t.key(b"d")
        t.graceful()
    return {"first_frame_ms":round(first,6),"edit_ms":round(edit,6),"undo_ms":round(undo,6),
            "rss_first_KiB":mem_first["VmRSS"],"rss_idle_100ms_KiB":mem_idle["VmRSS"],
            "rss_after_undo_KiB":mem_end["VmRSS"],
            "peak_through_undo_KiB":mem_end["VmHWM"]}


def distribution(values):
    require(bool(values),"empty distribution")
    ordered=sorted(values)
    return {"min":ordered[0],"max":ordered[-1],**{
        f"p{p}":ordered[math.ceil(len(ordered)*p/100)-1] for p in (50,95,99)}}


def command_output(args):
    try:
        return subprocess.check_output(args,text=True,stderr=subprocess.DEVNULL,timeout=5).strip()
    except (OSError,subprocess.SubprocessError):
        return "unavailable"


def run(binary,samples,sizes,fixture_dir=None):
    require(1<=samples<=100,"sample count bound")
    require(bool(sizes) and len(set(sizes))==len(sizes) and all(s in SIZES for s in sizes),"fixture sizes")
    require(binary.is_file(),"benchmark executable exists")
    with tempfile.TemporaryDirectory(prefix="axon-terminal-perf-",dir=fixture_dir) as directory:
        root=Path(directory)
        cpu="unknown"
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                cpu=line.split(":",1)[1].strip();break
        meta={"cache":"uncontrolled; each size reuses one generated file, fresh process per launch",
              "kernel":platform.release(),"machine":platform.machine(),"cpu_model":cpu,
              "logical_cpus":os.cpu_count(),"filesystem_type":command_output(["stat","-f","-c","%T",str(root)]),
              "viewport_rows":36,"viewport_columns":120,"python":platform.python_version(),
              "binary_sha256":digest(binary),"checkout_commit":command_output(["git","rev-parse","HEAD"]),
              "samples_per_size":samples,"fixture_utf8_row_bytes":len(ROW),
              "idle_observation_ms":100,
              "first_frame_interval":"host PTY setup + process launch to complete visible frame/cursor",
              "note":"checkout_commit identifies this checkout, not independently the supplied binary; no disk-cold/SSD/GPUI/IME claim"}
        batches=[]
        for size in sizes:
            fixture=root/"fixture.txt"
            write_fixture(fixture,size*MIB)
            before=digest(fixture)
            observations=[]
            for idx in range(samples):
                item=sample(binary,root,fixture,size*MIB)
                require(digest(fixture)==before,"fixture changed")
                observations.append(item)
                print(f"sample {size} MiB {idx+1}/{samples} passed",file=sys.stderr,flush=True)
            fixture.unlink()
            batches.append({"size_mib":size,"fixture_bytes":size*MIB,"fixture_sha256":before,
                            "samples":observations,
                            "summary":{metric:distribution([item[metric] for item in observations]) for metric in METRICS}})
    return {"schema":1,"conditions":meta,"batches":batches}


def main():
    require(sys.platform.startswith("linux"),"Linux PTY and /proc only")
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path,required=True)
    p.add_argument("--samples",type=int,default=30)
    p.add_argument("--sizes",default="0,1,10,100")
    p.add_argument("--fixture-dir",type=Path,help="existing directory for disposable synthetic fixture")
    args=p.parse_args()
    try: sizes=tuple(int(x) for x in args.sizes.split(","))
    except ValueError:p.error("sizes must be comma-separated 0,1,10,100 MiB")
    print(json.dumps(run(args.binary.resolve(),args.samples,sizes,args.fixture_dir),indent=2),flush=True)


if __name__=="__main__":
    main()
