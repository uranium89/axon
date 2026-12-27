"""Actual Linux terminal session-local clipboard gate; never host clipboard."""
from pathlib import Path
import sys
import tempfile
from recovery_pty import Terminal, require


def select_unicode(t):
    t.key(b"\x1b[C"*4+b"\x1b[1;2C"*3)


def run(binary):
    with tempfile.TemporaryDirectory(prefix="axon-clipboard-pty-") as tmp:
        root=Path(tmp)
        source=root/"source.txt";dest=root/"dest.txt"
        original="PRE|界\r\n🦀|TAIL".encode()
        source.write_bytes(original);dest.write_bytes(b"tail")
        with Terminal(binary,root,(source,)) as t:
            t.until(lambda s,r:"PRE|界" in s and "|TAIL" in s,"source editor")
            t.key(b"\x03")
            t.until(lambda s,r:"No selection; local clipboard unchanged" in s,"Ctrl+C no selection does not quit")
            select_unicode(t)
            t.key(b"\x03")
            t.until(lambda s,r:"Copied 9 bytes (local clipboard)" in s,"exact local copy")
            t.key(b"\x18")
            t.until(lambda s,r:"Cut 9 bytes (local clipboard)" in s and "PRE||TAIL" in s,"exact cut")
            require(source.read_bytes()==original,"cut no automatic save")
            t.key(b"\x1a")
            t.until(lambda s,r:"PRE|界" in s and "|TAIL" in s,"cut one undo")
            # Existing dirty semantics are monotonic; explicitly save the
            # restored identical buffer before testing the safe file switch.
            t.key(b"\x13")
            t.until(lambda s,r:"Saved" in s and source.read_bytes()==original,"restored source saved exact")
            t.key(b"\x10dest.txt")
            t.until(lambda s,r:"Open file" in s and "> dest.txt" in s,"destination picker")
            t.key(b"\r")
            t.until(lambda s,r:"Opened dest.txt" in s and "tail" in s,"cross-file open")
            t.key(b"\x16")
            t.until(lambda s,r:"Pasted 9 bytes (local clipboard)" in s and "界" in s and "tail" in s,"cross-file local paste")
            require(dest.read_bytes()==b"tail","paste RAM only")
            t.key(b"\x1a")
            t.until(lambda s,r:"界" not in s and "tail" in s,"paste one undo")
            # External terminal paste is still verbatim and does not replace
            # the local clipboard; undo it, then paste the local selection again.
            t.key(b"\x1b[200~Z\x1b[201~")
            t.until(lambda s,r:"Ztail" in s,"external bracketed paste")
            t.key(b"\x1a")
            t.until(lambda s,r:"Ztail" not in s and "tail" in s,"external paste undo")
            t.key(b"\x16")
            t.until(lambda s,r:"Pasted 9 bytes (local clipboard)" in s and "界" in s,"local clipboard preserved")
            t.key(b"\x1a\x11")
            t.until(lambda s,r:"Unsaved:" in s and "[D]iscard" in s,"dirty quit")
            t.key(b"d");t.graceful()
        require(source.read_bytes()==original and dest.read_bytes()==b"tail","both files intact")
        with Terminal(binary,root,("-r",source)) as t:
            t.until(lambda s,r:"PRE|界" in s and "[RO]" in s,"readonly source")
            t.key(b"\x16")
            t.until(lambda s,r:"cut and paste disabled" in s,"readonly paste denied")
            select_unicode(t)
            t.key(b"\x03")
            t.until(lambda s,r:"Copied 9 bytes (local clipboard)" in s,"readonly copy")
            t.key(b"\x18")
            t.until(lambda s,r:"cut and paste disabled" in s and "PRE|界" in s,"readonly cut denied")
            t.key(b"\x11");t.graceful()
        require(source.read_bytes()==original,"readonly source intact")
        with Terminal(binary,root,(dest,)) as t:
            t.until(lambda s,r:"tail" in s,"fresh session")
            t.key(b"\x16")
            t.until(lambda s,r:"Local clipboard empty" in s,"no persistence across exits")
            t.key(b"\x11");t.graceful()
        print("PASS: actual local UTF-8/CRLF copy/cut/paste, undo, cross-file, readonly, external paste and session disposal",flush=True)


if __name__=="__main__":
    require(sys.platform.startswith("linux"),"Linux-only")
    run(Path(sys.argv[1]).resolve())
