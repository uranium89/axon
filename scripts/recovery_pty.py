"""Actual Linux opt-in recovery CLI crash/restart gate; synthetic data only."""
import hashlib
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time

from isolation.tui_pty import Screen


def require(condition, stage):
    if not condition:
        raise RuntimeError("recovery PTY gate: " + stage)


class Terminal:
    def __init__(self, binary, root, args, extra_env=None):
        self.master, self.slave = pty.openpty()
        termios.tcsetwinsize(self.slave, (36,120))
        self.before = termios.tcgetattr(self.slave)
        env = {"TERM":"xterm-256color","HOME":str(root),"PATH":"/usr/local/bin:/usr/bin:/bin","LANG":"C.UTF-8"}
        if extra_env: env.update(extra_env)
        self.proc = subprocess.Popen([str(binary),*map(str,args)], stdin=self.slave,
                                     stdout=self.slave,stderr=self.slave,env=env)
        self.screen=Screen()
        self.raw=bytearray()

    def key(self, data):
        os.write(self.master,data)

    def until(self, predicate, stage, seconds=12):
        deadline=time.monotonic()+seconds
        while not predicate(self.screen.text(),self.raw.decode("utf-8","replace")):
            require(time.monotonic()<deadline and len(self.raw)<2**20,stage)
            if select.select([self.master],[],[],0.1)[0]:
                raw=os.read(self.master,65536)
                require(bool(raw),stage)
                self.raw.extend(raw)
                self.screen.feed(raw)

    def graceful(self, code=0):
        require(self.proc.wait(timeout=8)==code and termios.tcgetattr(self.slave)==self.before,
                "expected exit and terminal restore")

    def crash(self):
        self.proc.kill()
        require(self.proc.wait(timeout=8)<0,"actual signal death")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill(); self.proc.wait(timeout=5)
        os.close(self.master); os.close(self.slave)

    def __enter__(self):return self
    def __exit__(self,*_):self.close()


def record(directory, source, expected):
    paths=list(directory.glob("*.axonrec"))
    require(len(paths)==1,"one actual record")
    path=paths[0]
    key="doc-"+hashlib.sha256(str(source.resolve()).encode()).hexdigest()
    require(path.name==key+".axonrec","path-bound record name")
    data=path.read_bytes()
    require(data[:8]==b"AXONREC3" and hashlib.sha256(data[:-32]).digest()==data[-32:],
            "independent V3 full checksum")
    kl,pl,dl=struct.unpack_from("<IIQ",data,58)
    require(data[74:74+kl]==key.encode(),"exact key")
    require(data[74+kl:74+kl+pl]==str(source.resolve()).encode(),"exact source path")
    require(data[74+kl+pl:74+kl+pl+dl]==expected,"exact recovered bytes")
    return data


def run(binary):
    original="\ufeff界\r\n🦀".encode()
    edited="\ufeff界X\r\n🦀".encode()
    with tempfile.TemporaryDirectory(prefix="axon-recovery-pty-") as tmp:
        root=Path(tmp)
        source=root/"fixture.txt"
        directory=root/"state"
        args=("--recovery-dir",directory,source)
        for conflict in (True,False):
            source.write_bytes(original)
            with Terminal(binary,root,args) as t:
                t.until(lambda s,r:"Recovery on" in s,"opt-in editor")
                # Prove the process lease rejects a competing terminal.
                with Terminal(binary,root,args) as second:
                    second.until(lambda s,r:"already in use" in r,"exclusive recovery lease")
                    second.graceful(1)
                t.key(b"\x1b[F"+"X".encode())
                t.until(lambda s,r:"Recovery checkpoint" in s and "verified" in s,"acknowledged background checkpoint")
                checkpoint=record(directory,source,edited)
                require(source.read_bytes()==original,"checkpoint not file save")
                t.crash()
            require(source.read_bytes()==original and record(directory,source,edited)==checkpoint,
                    "crash retains exact journal and source")
            with Terminal(binary,root,args) as t:
                t.until(lambda s,r:"Type RESTORE" in r,"startup review")
                t.key(b"\r")
                t.until(lambda s,r:"Recovery cancelled" in r,"refusal")
                t.graceful()
            require(record(directory,source,edited)==checkpoint and source.read_bytes()==original,
                    "refusal changes nothing")
            if conflict:
                source.write_bytes(b"external\r\n")
            with Terminal(binary,root,args) as t:
                t.until(lambda s,r:"Type RESTORE" in r and ("CONFLICT:" in r)==conflict,"base conflict review")
                t.key(b"RESTORE\r")
                t.until(lambda s,r:"Recovery checkpoint" in s and ("界 X" in s or "界X" in s),"exact recovered RAM editor")
                t.key(b"\x13")
                if conflict:
                    t.until(lambda s,r:"Save conflict: file changed on disk" in s,"save conflict")
                    require(source.read_bytes()==b"external\r\n" and record(directory,source,edited)==checkpoint,
                            "conflict preserves both versions")
                    t.key(b"\x11")
                    t.until(lambda s,r:"Unsaved:" in s and "[D]iscard" in s,"explicit dirty discard")
                    t.key(b"d")
                else:
                    t.until(lambda s,r:"Recovery on" in s and source.read_bytes()==edited
                            and not list(directory.glob("*.axonrec")),"ordinary save and clear")
                    t.key(b"\x11")
                t.graceful()
            require(not list(directory.glob("*.axonrec")),"verified save/discard cleared journal")
            require(source.read_bytes()==(b"external\r\n" if conflict else edited),"final exact source")
            print("PASS: actual crash/restart/refusal/restore/" + ("conflict/discard" if conflict else "save/clear"),flush=True)
        # A dirty conflict can now leave normally without clearing its exact
        # checkpoint, then export to a separately selected new path.
        source.write_bytes(original)
        with Terminal(binary,root,args) as t:
            t.until(lambda s,r:"Recovery on" in s,"opt-in editor for keep")
            t.key(b"\x1b[FX")
            t.until(lambda s,r:"Recovery checkpoint" in s and "verified" in s,"verified before keep")
            checkpoint=record(directory,source,edited)
            source.write_bytes(b"external keep\r\n")
            t.key(b"\x13")
            t.until(lambda s,r:"Save conflict: file changed on disk" in s,"conflict before keep")
            t.key(b"\x1b[15~") # F5 review
            t.until(lambda s,r:"F4 keep checkpoint" in s,"independent keep review")
            t.key(b"\x1b")
            t.until(lambda s,r:"F4 keep checkpoint" not in s,"cancel keep review")
            t.key(b"\x1b[15~")
            t.until(lambda s,r:"F4 keep checkpoint" in s,"keep review again")
            t.key(b"\x1bOS") # distinct F4 confirm
            t.graceful()
        require(record(directory,source,edited)==checkpoint and source.read_bytes()==b"external keep\r\n","keep quit retains both versions")
        key="doc-"+hashlib.sha256(str(source.resolve()).encode()).hexdigest()
        listed=subprocess.check_output([str(binary),"--recovery-list",str(directory)],text=True)
        require(listed.strip()==key,"explicit list")
        dest=root/"copy.txt"
        copy=("--recovery-copy",directory,key,dest)
        with Terminal(binary,root,copy) as t:
            t.until(lambda s,r:"Type EXPORT" in r and hashlib.sha256(edited).hexdigest() in r,"copy review exact payload hash")
            t.key(b"\r")
            t.until(lambda s,r:"Export cancelled" in r,"cancel copy")
            t.graceful()
        require(not dest.exists() and record(directory,source,edited)==checkpoint,"copy refusal untouched")
        # Race a new destination into existence after review; final link must
        # refuse it without altering even a single byte.
        with Terminal(binary,root,copy) as t:
            t.until(lambda s,r:"Type EXPORT" in r,"race copy review")
            dest.write_bytes(b"existing")
            t.key(b"EXPORT\r")
            t.until(lambda s,r:"DestinationExists" in r,"atomic no-clobber race")
            t.graceful(1)
        require(dest.read_bytes()==b"existing","existing copy preserved")
        dest.unlink()
        dest.symlink_to(root/"missing")
        with Terminal(binary,root,copy) as t:
            t.until(lambda s,r:"DestinationExists" in r,"dangling symlink refusal")
            t.graceful(1)
        require(dest.is_symlink() and not (root/"missing").exists(),"symlink untouched")
        dest.unlink()
        source.unlink()
        with Terminal(binary,root,("--recovery-copy",directory,key,source)) as t:
            t.until(lambda s,r:"InvalidDestination" in r,"missing original still not an export destination")
            t.graceful(1)
        with Terminal(binary,root,copy) as t:
            t.until(lambda s,r:"Type EXPORT" in r,"deleted source copy review")
            t.key(b"EXPORT\r")
            t.until(lambda s,r:"Copy published" in r,"copy published")
            t.graceful()
        require(dest.read_bytes()==edited and not source.exists() and record(directory,source,edited)==checkpoint,"deleted-source export exact; journal retained")
        # Use a synthetic V2 record: legacy payload hash but untrusted metadata.
        journal=next(directory.glob("*.axonrec"))
        legacy=b"AXONREC2"+checkpoint[8:-32]+hashlib.sha256(edited).digest()
        journal.write_bytes(legacy)
        old_dest=root/"legacy.txt"
        with Terminal(binary,root,("--recovery-copy",directory,key,old_dest)) as t:
            t.until(lambda s,r:"InvalidRecord" in r,"ordinary copy refuses legacy")
            t.graceful(1)
        with Terminal(binary,root,("--legacy-recovery-copy",directory,key,old_dest)) as t:
            t.until(lambda s,r:"Type EXPORT" in r and "Legacy payload-only" in r and "Recorded original" not in r,"explicit legacy review")
            t.key(b"EXPORT\r")
            t.until(lambda s,r:"Copy published" in r,"legacy copy")
            t.graceful()
        require(old_dest.read_bytes()==edited and journal.read_bytes()==legacy and not source.exists(),"legacy payload copied unchanged, no original restore")
        journal.unlink() # synthetic test's own file only
        source.write_bytes(original)
        print("PASS: conflicting keep/quit, explicit copy, race/symlink no-clobber, deleted source and legacy salvage",flush=True)
        with Terminal(binary,root,(source,)) as t:
            t.until(lambda s,r:"fixture.txt" in s,"default editor")
            require("Recovery on" not in t.screen.text(),"default recovery disabled")
            t.key(b"\x11");t.graceful()
        require(not list(directory.glob("*.axonrec")),"default produced no checkpoint")
        print("PASS: default editor remains recovery-free",flush=True)


if __name__=="__main__":
    require(sys.platform.startswith("linux"),"Linux-only")
    run(Path(sys.argv[1]).resolve())
