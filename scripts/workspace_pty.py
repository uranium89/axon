"""Actual Linux keyboard workspace/new document gate. Synthetic paths only."""
from pathlib import Path
import sys
import tempfile
from recovery_pty import Terminal, require


def run(binary):
    with tempfile.TemporaryDirectory(prefix="axon-workspace-pty-") as tmp:
        root=Path(tmp); workspace=root/"workspace"; workspace.mkdir()
        nested=workspace/"nested"; nested.mkdir()
        source=nested/"fixture.txt"; source.write_bytes(b"original\r\n")
        outside=root/"outside.txt"; outside.write_bytes(b"outside")
        with Terminal(binary,root,(workspace,)) as t:
            t.until(lambda s,r:"Open file (Enter open, Esc cancel)" in s and "nested/fixture.txt" in s,"workspace picker opens at root")
            require("outside.txt" not in t.screen.text(),"outside directory not listed")
            t.key(b"\r")
            t.until(lambda s,r:"original" in s and "Opened nested/fixture.txt" in s,"selected actual document")
            t.key(b"X\x13")
            t.until(lambda s,r:"Saved" in s and source.read_bytes()==b"Xoriginal\r\n","write selected actual file")
            t.key(b"\x11"); t.graceful()
        require(outside.read_bytes()==b"outside","outside source untouched")
        with Terminal(binary,root,("-r",workspace)) as t:
            t.until(lambda s,r:"nested/fixture.txt" in s,"readonly workspace picker")
            t.key(b"\r")
            t.until(lambda s,r:"Xoriginal" in s and "[RO]" in s,"readonly selected file")
            t.key(b"Y\x13")
            t.until(lambda s,r:"Read-only: save disabled" in s,"readonly inherited")
            t.key(b"\x11");t.graceful()
        require(source.read_bytes()==b"Xoriginal\r\n","readonly source unchanged")
        empty=root/"empty";empty.mkdir()
        with Terminal(binary,root,(empty,)) as t:
            t.until(lambda s,r:"Workspace is empty" in s,"empty directory picker")
            t.key(b"\x1b")
            t.until(lambda s,r:"no document open" in s and "Open file (Enter open, Esc cancel)" not in s,"clean placeholder after cancel")
            t.key(b"Z\x13")
            t.until(lambda s,r:"No document open" in s,"placeholder cannot be saved")
            t.key(b"\x11");t.graceful()
        require(not list(empty.iterdir()),"placeholder did not create any file")
        print("PASS: exact workspace directory/picker, readonly and empty placeholder",flush=True)
        fresh=root/"new.txt"
        with Terminal(binary,root,("--new",fresh)) as t:
            t.until(lambda s,r:"New unsaved document" in s,"explicit new buffer")
            require(not fresh.exists(),"no implicit file create")
            t.key("界".encode())
            t.until(lambda s,r:"界" in s,"new Unicode edit")
            require(not fresh.exists(),"typing does not create file")
            t.key(b"\x13")
            t.until(lambda s,r:"Saved" in s and fresh.read_bytes()=="界".encode(),"explicit create on save")
            t.key(b"\x11");t.graceful()
        empty_file=root/"empty.txt"
        with Terminal(binary,root,("--new",empty_file)) as t:
            t.until(lambda s,r:"New unsaved document" in s,"empty named buffer")
            t.key(b"\x13")
            t.until(lambda s,r:"Saved 0 bytes" in s and empty_file.exists(),"explicit empty file creation")
            require(empty_file.read_bytes()==b"","zero-byte file")
            t.key(b"\x11");t.graceful()
        with Terminal(binary,root,("--new",root/"missing-parent"/"new.txt")) as t:
            t.until(lambda s,r:"parent must exist" in r,"missing parent refused")
            t.graceful(1)
        require(not (root/"missing-parent").exists(),"no implicit directory creation")
        discard=root/"discard.txt"
        with Terminal(binary,root,("--new",discard)) as t:
            t.until(lambda s,r:"New unsaved document" in s,"new discard buffer")
            t.key(b"draft\x11")
            t.until(lambda s,r:"Unsaved:" in s,"dirty quit asks")
            t.key(b"d");t.graceful()
        require(not discard.exists(),"discard does not create file")
        raced=root/"raced.txt"
        with Terminal(binary,root,("--new",raced)) as t:
            t.until(lambda s,r:"New unsaved document" in s,"new conflict buffer")
            raced.write_bytes(b"external")
            t.key(b"draft\x13")
            t.until(lambda s,r:"Save conflict" in s,"concurrent target refused")
            require(raced.read_bytes()==b"external","no overwrite")
            t.key(b"\x11")
            t.until(lambda s,r:"Unsaved:" in s,"conflict dirty edits kept")
            t.key(b"d");t.graceful()
        with Terminal(binary,root,("--new",fresh)) as t:
            t.until(lambda s,r:"already exists" in r,"existing new target refused")
            t.graceful(1)
        link=root/"link.txt";link.symlink_to(root/"missing")
        with Terminal(binary,root,("--new",link)) as t:
            t.until(lambda s,r:"already exists" in r,"dangling symlink target refused")
            t.graceful(1)
        require(link.is_symlink() and not (root/"missing").exists(),"dangling symlink unchanged")
        print("PASS: explicit empty new document save/discard/concurrent target/no-clobber",flush=True)


if __name__=="__main__":
    require(sys.platform.startswith("linux"),"Linux-only")
    run(Path(sys.argv[1]).resolve())
