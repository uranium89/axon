"""Actual opt-in editor UI on a synthetic file and disposable CI Docker only."""
import codecs
import json
import os
from pathlib import Path
import pty
import re
import select
import subprocess
import termios
import time
import unicodedata
import uuid


class Screen:
    """Small ANSI screen reader for Ratatui absolute cursor/diff rendering."""
    def __init__(self, rows=36, cols=120):
        self.rows, self.cols = rows, cols
        self.data = [[" "] * cols for _ in range(rows)]
        self.y = self.x = 0
        self.pending = ""
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")

    def feed(self, raw):
        data = self.pending + self.decoder.decode(raw)
        self.pending = ""
        i = 0
        while i < len(data):
            ch = data[i]
            if ch == "\x1b":
                if i + 1 == len(data):
                    self.pending = data[i:]
                    return
                if data[i+1] == "[":
                    match = re.match(r"\x1b\[([0-?]*)([ -/]*)([@-~])", data[i:])
                    if not match:
                        self.pending = data[i:]
                        return
                    params, _, command = match.groups()
                    if not params.startswith(("?", ">", "!")):
                        nums = [int(v) if v.isdigit() else 0 for v in params.split(";")]
                        n = nums[0] or 1
                        if command in ("H","f"):
                            self.y = min(self.rows-1,n-1)
                            self.x = min(self.cols-1,(nums[1] or 1)-1 if len(nums)>1 else 0)
                        elif command == "A": self.y = max(0,self.y-n)
                        elif command == "B": self.y = min(self.rows-1,self.y+n)
                        elif command == "C": self.x = min(self.cols-1,self.x+n)
                        elif command == "D": self.x = max(0,self.x-n)
                        elif command == "G": self.x = min(self.cols-1,n-1)
                        elif command == "d": self.y = min(self.rows-1,n-1)
                        elif command == "J" and nums[0] in (2,3):
                            self.data = [[" "]*self.cols for _ in range(self.rows)]
                        elif command == "K":
                            if nums[0]==2: self.data[self.y]=[" "]*self.cols
                            elif nums[0]==1: self.data[self.y][:self.x+1]=[" "]*(self.x+1)
                            else: self.data[self.y][self.x:]=[" "]*(self.cols-self.x)
                    i += match.end()
                    continue
                i += 2
                continue
            if ch == "\r": self.x=0
            elif ch == "\n": self.y=min(self.rows-1,self.y+1)
            elif ord(ch)>=32 and ord(ch)!=127:
                if not unicodedata.combining(ch) and self.x<self.cols:
                    self.data[self.y][self.x]=ch
                    width=2 if unicodedata.east_asian_width(ch) in ("W","F") else 1
                    if width==2 and self.x+1<self.cols:self.data[self.y][self.x+1]=" "
                    self.x=min(self.cols,self.x+width)
            i+=1

    def text(self):
        return "\n".join("".join(row) for row in self.data)


def exercise_agent(binary, directory, docker, image, namespaces, port,
                   factory_ids, process_start, wait_until):
    def require(condition, stage):
        if not condition:
            raise RuntimeError("TUI agent gate: " + stage)
    baseline = factory_ids()
    original = "PRIVATE_PREFIX|界\r\n🦀|PRIVATE_SUFFIX".encode()
    for mode in ("normal", "refuse", "cancel", "patch", "patch-refuse"):
        root = directory / ("tui-agent-" + uuid.uuid4().hex)
        root.mkdir()
        source = root / "fixture.txt"
        source.write_bytes(original)
        config_dir = root / "docker-config"
        config_dir.mkdir(mode=0o700)
        profile = root / "profile.json"
        profile.write_text(json.dumps({"schema_version":1,"name":"offline-preview","docker":docker.binary,
                                       "private_config":str(config_dir),"image":image,
                                       "entrypoint":"/probe",
                                       "args":["session-"+mode,*namespaces,str(port)]}))
        profile.chmod(0o600)
        env={"TERM":"xterm-256color","HOME":str(root),"PATH":"/usr/local/bin:/usr/bin:/bin","LANG":"C.UTF-8"}
        if mode=="normal":
            # Refusal must occur before terminal setup or worker creation.
            # Use a future version of the otherwise valid named profile.
            rejected = root / "unsupported.json"
            future = json.loads(profile.read_text())
            future["schema_version"] = 2
            rejected.write_text(json.dumps(future))
            rejected.chmod(0o600)
            before_profile = rejected.read_bytes()
            probe = subprocess.run([str(binary),"--offline-agent-config",str(rejected),str(source)],
                                   stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.PIPE,
                                   env=env,timeout=5)
            require(probe.returncode!=0 and b"explicit offline profile refused: UnsupportedVersion" in probe.stderr,
                    "unknown schema refusal before editor")
            require(factory_ids()==baseline and source.read_bytes()==original and
                    rejected.read_bytes()==before_profile,"no worker or file change on schema refusal")
            print("PASS: unsupported profile rejected before editor or worker; source/profile unchanged",flush=True)
            fifo = root / "fifo-profile"
            os.mkfifo(fifo,0o600)
            probe = subprocess.run([str(binary),"--offline-agent-config",str(fifo),str(source)],
                                   stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.PIPE,
                                   env=env,timeout=5)
            require(probe.returncode!=0 and b"explicit offline profile refused: Invalid" in probe.stderr,
                    "FIFO profile refusal before editor")
            require(factory_ids()==baseline and source.read_bytes()==original,
                    "no worker or source change after FIFO refusal")
            print("PASS: FIFO profile refused promptly before editor or worker",flush=True)
        master, slave=pty.openpty()
        proc=None
        try:
            termios.tcsetwinsize(slave,(36,120))
            before=termios.tcgetattr(slave)
            proc=subprocess.Popen([str(binary),"--offline-agent-config",str(profile),str(source)],
                                  stdin=slave,stdout=slave,stderr=slave,env=env)
            screen=Screen()
            def until(predicate,stage,seconds=12):
                deadline=time.monotonic()+seconds
                total=0
                while not predicate(screen.text()):
                    require(time.monotonic()<deadline and total<2**20,stage)
                    if select.select([master],[],[],0.1)[0]:
                        raw=os.read(master,65536)
                        require(bool(raw),stage)
                        total+=len(raw)
                        screen.feed(raw)
            def key(value):os.write(master,value)
            until(lambda t:"fixture.txt" in t and "F8 Agent" in t,"initial editor")
            key(b"\x1b[C"*15+b"\x1b[1;2C"*3)
            key(b"\x1b[19~")
            until(lambda t:"Selected: fixture.txt" in t and "bytes 15..24" in t,"selected range and compose")
            key(b"Explain selected\r")
            until(lambda t:"F9 approve exact review" in t and "Review SHA-256:" in t and "Explain selected" in t,"complete review")
            require(factory_ids()!=baseline,"actual sandbox before approval")
            # Enter again must not authorize; distinct F9 or Esc only.
            key(b"\r")
            if mode=="refuse":
                key(b"\x1b")
                until(lambda t:"Phase: Refused" in t and "Esc: return to editor" in t,"review refusal")
            else:
                # A duplicate F9 must not send a second prompt or replace
                # the terminal result, even if the first phase is still visible.
                key(b"\x1b[20~\x1b[20~" if mode=="normal" else b"\x1b[20~")
                if mode=="normal":
                    until(lambda t:"Phase: Ended" in t and "chunk\\u{1b}" in t and "Esc: return to editor" in t,"approved turn and escaped output")
                elif mode.startswith("patch"):
                    until(lambda t:"Phase: Ended" in t and "F10 review proposed patch" in t,"separate proposal available")
                    require(factory_ids()==baseline and source.read_bytes()==original,"cleanup before patch review")
                    key(b"\x1b[23~")  # F11 before F10 must never apply.
                    key(b"\x1b[21~")
                    until(lambda t:"F11 apply exact patch" in t and "Patch SHA-256:" in t and 'Selected before: "界' in t and 'Selected after: "中' in t,"exact patch review")
                    key(b"\r\x1b[20~")
                    require(source.read_bytes()==original,"review did not save")
                    if mode=="patch":
                        # Two F11 presses still apply exactly one transaction.
                        key(b"\x1b[23~\x1b[23~")
                        until(lambda t:"Patch applied in memory" in t and "Esc: return to editor" in t,"independent RAM apply")
                    else:
                        key(b"\x1b")
                        until(lambda t:"Patch rejected; document unchanged" in t and "Esc: return to editor" in t,"reject exact patch")
                else:
                    until(lambda t:"Phase: Running" in t and "partial" in t,"approved blocked stream")
                    new=factory_ids()-baseline
                    require(len(new)==1,"exact owned blocked container")
                    cid=next(iter(new))
                    info=docker.inspect(cid)
                    label=info["Config"]["Labels"].get("org.axon.lease","")
                    require(re.fullmatch(r"[0-9a-f]{32}",label) and info["Name"]=="/axon-offline-"+label and info["Image"]==image,"owned identity")
                    pids=[]
                    def descendants():
                        nonlocal pids
                        pids=[int(p.strip()) for p in docker.run("container","top",cid,"-eo","pid").splitlines()[1:]]
                        return len(set(pids))==2 and all(p>1 for p in pids)
                    wait_until(descendants,"TUI agent descendant not observed",seconds=5)
                    identities={p:process_start(p) for p in pids}
                    require(all(t is not None for t in identities.values()),"actual process identities")
                    key(b"\x1b")
                    until(lambda t:"Phase: Cancelled" in t and "partial" in t and "Esc: return to editor" in t,"verified cancellation with partial")
                    wait_until(lambda:all(process_start(p)!=stamp for p,stamp in identities.items()),
                               "TUI cancelled process still present")
            require(factory_ids()==baseline,"verified sandbox disappearance")
            require(source.read_bytes()==original,"source untouched")
            key(b"\x1b")
            until(lambda t:"Offline agent ·" not in t,"return to editor")
            if mode=="patch":
                until(lambda t:"PRIVATE_PREFIX|中" in t,"applied editor text")
                key(b"\x1a")
                until(lambda t:"PRIVATE_PREFIX|界" in t,"undo exact editor text")
            elif mode=="patch-refuse":
                until(lambda t:"PRIVATE_PREFIX|界" in t,"rejected editor text")
            key(b"\x11")
            if mode=="patch":
                until(lambda t:"Unsaved:" in t and "[D]iscard" in t and "[S]ave" in t,"dirty undo requires explicit quit decision")
                key(b"d")  # explicit discard, no disk save
            require(proc.wait(timeout=8)==0 and termios.tcgetattr(slave)==before,"clean editor quit and terminal restore")
            require(source.read_bytes()==original,"source unchanged at exit")
            print("PASS: actual TUI keyboard "+mode+"; exact selection, verified sandbox cleanup, source unchanged",flush=True)
        finally:
            if proc is not None and proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
            os.close(master)
            os.close(slave)
