"""Actual Linux workspace picker eligibility and revalidation; synthetic only."""
from pathlib import Path
import sys
import tempfile
from recovery_pty import Terminal, require


def run(binary):
    with tempfile.TemporaryDirectory(prefix="axon-picker-text-") as d, tempfile.TemporaryDirectory(prefix="axon-picker-outside-") as o:
        root, outside = Path(d), Path(o)
        source=root/"keep.txt"
        source.write_text("KEEP visible", encoding="utf8")
        (root/"good.txt").write_text("eligible 界", encoding="utf8")
        (root/"binary.txt").write_bytes(b"a"*65537+b"\x00")
        (root/"invalid.txt").write_bytes(b"a"*65537+b"\xff")
        with (root/"oversized.txt").open("wb") as stream:
            stream.truncate(8*1024*1024+1)
        secret=outside/"secret.txt"
        secret.write_text("OUTSIDE fixture", encoding="utf8")
        (root/"linked.txt").symlink_to(secret)
        race=root/"race.txt"
        race.write_text("eligible before selection", encoding="utf8")
        race_big=root/"race-big.txt"
        race_big.write_text("eligible before growth",encoding="utf8")
        with Terminal(binary,root,(source,)) as t:
            t.until(lambda s,r:"KEEP visible" in s,"original editor")
            t.key(b"\x10")
            t.until(lambda s,r:"1 oversized, 2 non-text" in s and "> good.txt" in s,
                    "visible exclusion counts and valid files")
            require(all(name not in t.screen.text() for name in ("binary.txt","invalid.txt","oversized.txt","linked.txt")),
                    "no ineligible candidate listed")
            t.key(b"binary.txt")
            t.until(lambda s,r:"No matching files" in s and "2 non-text" in s,"binary not filterable")
            t.key(b"\x1b")
            t.until(lambda s,r:"Open file" not in s and "KEEP visible" in s,"return to editor")
            t.key(b"\x10race.txt")
            t.until(lambda s,r:"> race.txt" in s,"initially valid candidate")
            race.unlink()
            race.symlink_to(secret)
            t.key(b"\r")
            t.until(lambda s,r:"Refused symlink" in s and "KEEP visible" in s,"replaced target refused")
            require("OUTSIDE fixture" not in t.screen.text(),"outside source never opened")
            t.key(b"\x10race-big.txt")
            t.until(lambda s,r:"> race-big.txt" in s,"initially small candidate")
            with race_big.open("wb") as stream:
                stream.truncate(8*1024*1024+1)
            t.key(b"\r")
            t.until(lambda s,r:"picker limit 8 MiB" in s and "KEEP visible" in s,"changed size refused")
            t.key(b"\x10good.txt")
            t.until(lambda s,r:"> good.txt" in s,"valid UTF8 candidate")
            t.key(b"\r")
            t.until(lambda s,r:"eligible 界" in s and "Opened good.txt" in s,"valid scoped opening")
            t.key(b"\x11");t.graceful()
        require(source.read_text()=="KEEP visible" and secret.read_text()=="OUTSIDE fixture","originals unchanged")
        print("PASS actual picker excludes oversized, late NUL, invalid UTF-8 and symlinks; revalidates selection",flush=True)


if __name__=="__main__":
    require(sys.platform.startswith("linux"),"Linux-only")
    run(Path(sys.argv[1]).resolve())
