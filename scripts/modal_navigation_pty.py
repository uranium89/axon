"""Real Linux optional modal navigation + configurable command-help gate."""
from pathlib import Path
import subprocess
import sys
import tempfile

from recovery_pty import Terminal, require


def run(binary):
    with tempfile.TemporaryDirectory(prefix="axon-modal-pty-") as d:
        root = Path(d)
        source = root/"modal.txt"
        original = "ab界\r\nsecond\r\n".encode()
        source.write_bytes(original)
        destination=root/"dest.txt"
        destination.write_text("DEST",encoding="utf8")
        overrides = {"AXON_MODAL_NAV":"1", "AXON_KEY_SAVE":"Ctrl+W",
                     "AXON_KEY_QUIT":"F6"}
        env = {"PATH":"/usr/local/bin:/usr/bin:/bin","HOME":str(root),**overrides}
        help_text = subprocess.check_output([str(binary),"--help"], env=env, text=True)
        require("[NAV]" in help_text and "Ctrl+W" in help_text
                and "Ctrl+Q" in help_text and "Ctrl+S" not in help_text,
                "help uses actual remap and rejects fixed F6")
        for chord in ("Ctrl+P","F1","Ctrl+F","Ctrl+R","Ctrl+C","Ctrl+X","Ctrl+V"):
            require(chord in help_text, "active shortcut listed: "+chord)
        with Terminal(binary,root,(source,),overrides) as t:
            t.until(lambda s,r:"ab界" in s and "[NAV]" in s and "Ctrl+W" in s,"opt-in NAV")
            # No plain editing, q quit or bracketed paste in navigation.
            t.key(b"llqz\x7f\x1b[200~BLOCK\x1b[201~")
            t.until(lambda s,r:"terminal paste ignored" in s and "[NAV]" in s,"visible NAV paste refusal")
            t.key(b"iX")
            t.until(lambda s,r:"abX界" in s and "[INSERT]" in s,"exact insert after navigation")
            t.key(b"\x1b")
            t.until(lambda s,r:"[NAV]" in s,"standalone Escape leaves insert")
            t.key(b"hiY")
            t.until(lambda s,r:"abYX界" in s and "[INSERT]" in s,"Escape, move left, and i")
            t.key(b"\x1a")
            t.until(lambda s,r:"abX界" in s and "abYX界" not in s,"standard undo in INSERT")
            t.key(b"\x1b")
            t.until(lambda s,r:"[NAV]" in s,"standalone Escape returns NAV")
            t.key(b"\x1a")
            t.until(lambda s,r:"ab界" in s and "abX界" not in s and "[NAV]" in s,"standard undo in NAV")
            t.key(b"\x17")
            t.until(lambda s,r:"Saved" in s and "[NAV]" in s,"remapped save and mode after status")
            require(source.read_bytes()==original,"NAV did not mutate source")
            t.key(b"\x1bOPctrl+w")
            t.until(lambda s,r:"Command palette" in s and "Save document" in s and "Ctrl+W" in s,
                    "palette lists remapped command")
            t.key(b"\x1b")
            t.until(lambda s,r:"Command palette" not in s and "[NAV]" in s,"Escape closes palette only")
            t.key(b"\x06second")
            t.until(lambda s,r:"Search [Literal]" in s and "1 match" in s,"overlay owns typed query")
            t.key(b"\x1b")
            t.until(lambda s,r:"Search [Literal]" not in s and "[NAV]" in s,"Escape closes search only")
            t.key(b"i")
            t.until(lambda s,r:"[INSERT]" in s,"enter INSERT before file switch")
            t.key(b"\x10dest.txt")
            t.until(lambda s,r:"Open file" in s and "> dest.txt" in s,"picker owns query")
            t.key(b"\r")
            t.until(lambda s,r:"DEST" in s and "[NAV]" in s,"new document resets to NAV")
            t.key(b"\x11");t.graceful()
        require(source.read_bytes()==original and destination.read_text()=="DEST","modal interaction source intact")
        # A modified fixed key remains a valid command; bare F6 was reserved.
        with Terminal(binary,root,(source,),{"AXON_KEY_SAVE":"Ctrl+F6"}) as t:
            t.until(lambda s,r:"Ctrl+F6" in s and "[NAV]" not in s,"modified key status, default editing")
            t.key(b"M")
            t.until(lambda s,r:"Mab界" in s,"ordinary editing")
            t.key(b"\x1b[17;5~") # xterm Ctrl+F6
            t.until(lambda s,r:"Saved" in s and source.read_bytes()==b"M"+original,"modified F6 saved rather than LSP toggle")
            t.key(b"\x11");t.graceful()
        source.write_bytes(original)
        with Terminal(binary,root,("-r",source),{"AXON_MODAL_NAV":"1"}) as t:
            t.until(lambda s,r:"[RO]" in s and "[NAV]" in s,"readonly NAV")
            t.key(b"iX\x1b[200~RO-PAYLOAD\x1b[201~")
            t.until(lambda s,r:"Read-only: terminal paste disabled" in s and "[NAV]" in s,"readonly refusal")
            t.key(b"q");t.graceful()
        require(source.read_bytes()==original,"readonly remained unchanged")
        with Terminal(binary,root,(source,)) as t:
            t.until(lambda s,r:"ab界" in s and "[NAV]" not in s,"default nonmodal")
            t.key(b"hqi")
            t.until(lambda s,r:"hqiab界" in s,"default ordinary text")
            t.key(b"\x11")
            t.until(lambda s,r:"Unsaved:" in s and "[D]iscard" in s,"ordinary dirty quit")
            t.key(b"d");t.graceful()
        require(source.read_bytes()==original,"default discard intact")
        print("PASS actual modal/default navigation, remaps/help/palette, overlay focus, undo/save, readonly and unchanged file",flush=True)


if __name__=="__main__":
    require(sys.platform.startswith("linux"),"Linux only")
    run(Path(sys.argv[1]).resolve())
