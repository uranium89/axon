"""Actual terminal Save / Save-and-quit with a synthetic LSP protocol peer."""
import json
from pathlib import Path
import sys
import tempfile
from recovery_pty import Terminal, require

PEER=r'''#!/usr/bin/env python3
import json,sys
def read():
    n=None
    while True:
        line=sys.stdin.buffer.readline()
        if not line:return None
        if line in (b'\r\n',b'\n'):break
        if line.lower().startswith(b'content-length:'):n=int(line.split(b':',1)[1])
    return json.loads(sys.stdin.buffer.read(n)) if n is not None else None
def send(obj):
    data=json.dumps(obj).encode()
    sys.stdout.buffer.write(("Content-Length: %d\r\n\r\n"%len(data)).encode()+data)
    sys.stdout.buffer.flush()
while True:
    msg=read()
    if msg is None:break
    method=msg.get("method")
    mid=msg.get("id")
    if method=="initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"capabilities":{"positionEncoding":"utf-8","textDocumentSync":{"openClose":True,"change":1,"save":{"includeText":True}}}}})
    elif method in ("textDocument/didOpen","textDocument/didChange","textDocument/didSave","textDocument/didClose","shutdown"):
        with open("wire.jsonl","a",encoding="utf-8") as f:
            f.write(json.dumps(msg,ensure_ascii=False)+"\n")
            f.flush()
        if method=="shutdown":send({"jsonrpc":"2.0","id":mid,"result":None})
    elif method=="exit":break
'''

def run(binary):
    with tempfile.TemporaryDirectory(prefix="axon-lsp-save-pty-") as tmp:
        root=Path(tmp); ws=root/"workspace";ws.mkdir()
        source=ws/"main.rs";source.write_bytes(b"fn main() {}\r\n")
        peer=root/"peer.py";peer.write_text(PEER);peer.chmod(0o700)
        log=ws/"wire.jsonl"
        def events():
            if not log.exists():return []
            try:return [json.loads(line) for line in log.read_text().splitlines()]
            except json.JSONDecodeError:return []
        def saves():
            return [m for m in events() if m.get("method")=="textDocument/didSave"]
        with Terminal(binary,root,(source,),{"AXON_LSP_BIN":str(peer),"AXON_LSP_ROOT":str(ws)}) as t:
            t.until(lambda s,r:"LSP[off F6]" in s,"explicit LSP off")
            require(not log.exists(),"no auto analyzer start")
            t.key(b"\x1b[17~")
            t.until(lambda s,r:"LSP[pid=" in s and bool(events()),"explicit peer initialization")
            require(not saves(),"no didSave on open")
            t.key("界".encode()+b"\x13")
            t.until(lambda s,r:"Saved" in s and len(saves())==1,"normal Save and exact didSave")
            require(saves()[0]["params"]["text"]=="界fn main() {}\n" and source.read_bytes()=="界fn main() {}\r\n".encode(),"exact LF shadow and disk CRLF")
            t.key(b"X\x11")
            t.until(lambda s,r:"Unsaved:" in s and "[S]ave" in s,"dirty quit")
            t.key(b"s")
            t.graceful()
        sent=saves()
        require(len(sent)==2 and sent[1]["params"]["text"]=="界Xfn main() {}\n","save-and-quit notification before teardown")
        require(source.read_bytes()=="界Xfn main() {}\r\n".encode(),"disk save exact")
        all_events=events()
        last_save=max(i for i,m in enumerate(all_events) if m.get("method")=="textDocument/didSave")
        shutdowns=[i for i,m in enumerate(all_events) if m.get("method")=="shutdown"]
        require(bool(shutdowns) and last_save<shutdowns[0],"save before graceful LSP shutdown")
        print("PASS: actual keyboard Save and Save-and-quit notify negotiated fake LSP before teardown; exact LF shadow/disk CRLF",flush=True)

if __name__=="__main__":
    require(sys.platform.startswith("linux"),"Linux-only")
    run(Path(sys.argv[1]).resolve())
