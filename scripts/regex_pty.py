"""Actual Linux keyboard regex search + frozen replacement preview gate."""
from pathlib import Path
import sys
import tempfile
from recovery_pty import Terminal, require


def run(binary):
    with tempfile.TemporaryDirectory(prefix="axon-regex-pty-") as tmp:
        root=Path(tmp)
        source=root/"search.txt"
        original=b"alpha-12\r\nbeta-34\r\nliteral .+\r\n"
        source.write_bytes(original)
        with Terminal(binary,root,(source,)) as t:
            t.until(lambda s,r:"alpha-12" in s and "beta-34" in s,"editor")
            t.key(b"\x06[")
            t.until(lambda s,r:"Search [Literal]" in s and "No matches" in s,"default literal")
            t.key(b"\x1bOR") # F3
            t.until(lambda s,r:"Search [Regex]" in s and "invalid or unsupported pattern" in s,"invalid regex error")
            t.key(b"\x7f([a-z]+)-([0-9]+)")
            t.until(lambda s,r:"Search [Regex]" in s and "2 matches" in s,"bounded regex matches")
            t.key(b"\r\r\x1b")
            t.until(lambda s,r:"Search [Regex]" not in s,"search closes with selected match")
            t.key(b"X")
            t.until(lambda s,r:"alpha-12" in s and "beta-34" not in s and "X" in s,"next match selects exact second range")
            t.key(b"\x1a")
            t.until(lambda s,r:"beta-34" in s,"selection replacement undo")
            t.key(b"\x12\t$2:$1\r")
            t.until(lambda s,r:"Regex replace preview" in s and "2 matches" in s and "12:alpha" in s and "34:beta" in s,"exact captured sample preview")
            require(source.read_bytes()==original,"review does not save")
            t.key(b"\r")
            t.until(lambda s,r:"Regex replace preview" in s,"Enter never applies regex")
            t.key(b"\x1b")
            t.until(lambda s,r:"Regex replace preview" not in s and "alpha-12" in s and "beta-34" in s,"refusal unchanged")
            t.key(b"\x12\r")
            t.until(lambda s,r:"Regex replace preview" in s and "12:alpha" in s,"second explicit review")
            t.key(b"y")
            t.until(lambda s,r:"12:alpha" in s and "34:beta" in s and "Regex replace preview" not in s,"distinct Y applies")
            require(source.read_bytes()==original,"applied RAM only")
            t.key(b"\x1a")
            t.until(lambda s,r:"alpha-12" in s and "beta-34" in s and "12:alpha" not in s,"one undo restores both")
            t.key(b"\x11")
            t.until(lambda s,r:"Unsaved:" in s and "[D]iscard" in s,"dirty undo asks")
            t.key(b"d")
            t.graceful()
        require(source.read_bytes()==original,"source unchanged")
        print("PASS: actual regex toggle/error/next, capture preview/refusal/confirm and one undo; default literal",flush=True)


if __name__=="__main__":
    require(sys.platform.startswith("linux"),"Linux-only")
    run(Path(sys.argv[1]).resolve())
