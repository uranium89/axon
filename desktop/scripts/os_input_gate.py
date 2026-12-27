#!/usr/bin/env python3
"""Authorized disposable CI only: real X11 input method and external AT-SPI client.
No application-side synthetic keystrokes, no user data, no screen capture/upload.
"""
import argparse
import ast
import os
from pathlib import Path
import re
import signal
import shutil
import subprocess
import tempfile
import time

TELEX_KEYS = list("tieengs") + ["space"] + list("vieetj") + ["space"] + list("nguwowif") + ["space"]
EXPECTED = "tiếng việt người ".encode()
SCHEMA = "org.freedesktop.ibus.engine.unikey"

def command(args, timeout=8, check=True):
    result = subprocess.run(args, text=True, capture_output=True, timeout=timeout)
    if check and result.returncode:
        raise RuntimeError(f"{args[0]} returned {result.returncode}: {result.stderr.strip()}")
    return result.stdout.strip()

def wait_for(fn, seconds=15, label="condition"):
    deadline = time.monotonic() + seconds
    last = None
    while time.monotonic() < deadline:
        try:
            last = fn()
            if last:
                return last
        except (RuntimeError, subprocess.TimeoutExpired, OSError) as exc:
            last = str(exc)
        time.sleep(.15)
    raise RuntimeError(f"timed out waiting for {label}: {last!r}")

def start(args, logfile, extra_env=None):
    env = os.environ.copy()
    if extra_env: env.update(extra_env)
    with open(logfile, "w", encoding="utf-8") as log:
        return subprocess.Popen(args, env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)

def stop(proc):
    if proc.poll() is None:
        try: os.killpg(proc.pid, signal.SIGTERM)
        except ProcessLookupError: return
        try: proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL); proc.wait(timeout=5)

def focus_window(regex, proc):
    def find():
        if proc.poll() is not None: raise RuntimeError(f"target process exited {proc.returncode}")
        ids = command(["xdotool", "search", "--onlyvisible", "--name", regex], check=False).splitlines()
        return ids[0] if len(ids) == 1 else None
    window = wait_for(find, 20, f"unique visible X11 window {regex}")
    command(["xdotool", "windowfocus", "--sync", window])
    assert command(["xdotool", "getwindowfocus"]) == window, "X11 focus did not reach requested window"
    time.sleep(.3)
    return window

def key(*keys):
    # XTEST sends physical key events to the focused X11 window; never inject
    # composed Unicode text or a clipboard payload into the editor.
    command(["xdotool", "key", "--clearmodifiers", "--delay", "75", *keys], timeout=25)
    time.sleep(.35)

def engine():
    command(["ibus", "engine", "Unikey"])
    assert wait_for(lambda: command(["ibus", "engine"]) == "Unikey", label="active Unikey engine")
    time.sleep(.4)

def saved_bytes(path, expected, reference=False):
    # Mousepad may append exactly one final LF by its document preference.
    choices = [expected] + ([expected+b"\n"] if reference else [])
    key("ctrl+s")
    try: wait_for(lambda: path.read_bytes() in choices, 12, "expected saved synthetic bytes")
    except RuntimeError as exc: raise RuntimeError(f"saved bytes {path.read_bytes()!r}; expected {choices!r}") from exc
    data = path.read_bytes()
    print(f"Verified {path.name}: {data!r}", flush=True)
    return data

def ime_gate(binary, root):
    gsettings = ["gsettings", "set", SCHEMA]
    command(gsettings + ["input-method", "'telex'"])
    command(gsettings + ["output-charset", "'unicode'"])
    assert command(["gsettings","get",SCHEMA,"input-method"]) == "'telex'"
    assert command(["gsettings","get",SCHEMA,"output-charset"]) == "'unicode'"
    # Xvfb has a standard keyboard layout; Telex transforms ASCII keystrokes.
    # IBus's engine CLI otherwise attempts the engine-specific setxkbmap
    # operation after setting the engine, which fails on the isolated display.
    # Official IBus use-system-keyboard-layout keeps the actual X11 keymap.
    general = "org.freedesktop.ibus.general"
    command(["gsettings","set",general,"use-system-keyboard-layout","true"])
    assert command(["gsettings","get",general,"use-system-keyboard-layout"]) == "true"
    keymap = command(["setxkbmap","-query"])
    print("Isolated X11 keyboard layout:\n"+keymap,flush=True)
    assert re.search(r"(?m)^layout:\s+us\s*$", keymap), keymap
    daemon = start(["ibus-daemon","--xim","--replace","--panel","disable"], root/"ibus.log")
    apps = []
    try:
        wait_for(lambda: "Unikey" in command(["ibus","list-engine","--name-only"]).splitlines(), 25, "IBus registered Unikey")
        # The GTK-specific IBus module is not part of these pinned packages.
        # Use the existing GTK XIM path, identical to Axon's X11 IM service,
        # rather than accidentally routing raw keystrokes to GtkIMContextSimple.
        if shutil.which("xprop"):
            servers=wait_for(lambda: (v if "@server=ibus" in (v:=command(["xprop","-root","XIM_SERVERS"],check=False)) else None),15,"IBus XIM registered on X11")
            print("Actual X11 IM server:",servers,flush=True)
        reference_error=None
        mousepad=None
        try:
            engine()
            reference = root/"reference.txt"; reference.write_bytes(b"")
            mousepad = start(["mousepad",str(reference)],root/"mousepad.log",{"GTK_IM_MODULE":"xim","GDK_BACKEND":"x11"}); apps.append(mousepad)
            focus_window("reference.txt",mousepad); engine()
            key(*TELEX_KEYS); saved_bytes(reference,EXPECTED,reference=True)
            # Cancel a pending preedit and commit sentinel; no unsaved false pass.
            key("a","BackSpace","x","space"); saved_bytes(reference,EXPECTED+b"x ",reference=True)
            print("PASS OS IBus Unikey Telex reference Mousepad phrase/final space and preedit cancellation",flush=True)
        except (RuntimeError, AssertionError, subprocess.TimeoutExpired, OSError) as exc:
            reference_error=exc
            print(f"FAIL OS IBus reference: {exc}; continue independent Axon diagnostic",flush=True)
        finally:
            if mousepad is not None:
                stop(mousepad);apps.remove(mousepad)
        target=root/"axon-unikey.txt";target.write_bytes(b"")
        axon=start([binary,str(target)],root/"axon.log", {"AXON_SYNTHETIC_OS_PROBE":"1"});apps.append(axon)
        focus_window("^Axon$",axon);engine()
        key(*TELEX_KEYS); saved_bytes(target,EXPECTED)
        # Undo at least the last committed word or its final separator; redo
        # must restore exactly including the final ASCII space.
        key("ctrl+z");key("ctrl+s")
        wait_for(lambda: target.read_bytes()!=EXPECTED,12,"real native undo persisted")
        undone=target.read_bytes();assert EXPECTED.startswith(undone) and len(undone)<len(EXPECTED),f"unexpected undo bytes {undone!r}"
        key("ctrl+y");saved_bytes(target,EXPECTED)
        key("a","BackSpace","x","space");saved_bytes(target,EXPECTED+b"x ")
        log=(root/"axon.log").read_text(errors="replace")
        print("Actual XIM adapter observations: marks=%d commits=%d cancel=%d unicode-key=%d" % (log.count("AXON_OS_INPUT_MARK"),log.count("AXON_OS_INPUT_COMMIT"),log.count("AXON_OS_INPUT_CANCEL"),log.count("AXON_OS_UNICODE_KEY")),flush=True)
        assert "AXON_OS_INPUT_COMMIT" in log or "AXON_OS_UNICODE_KEY" in log, "no observed real native Unicode input callback"
        print("PASS OS X11 IBus Unikey Telex Axon phrase/final space undo redo and preedit cancellation",flush=True)
        if reference_error is not None:
            raise RuntimeError("Reference failed; Axon diagnostic cannot establish comparative acceptance") from reference_error
    except BaseException:
        for name in ("ibus.log","mousepad.log","axon.log"):
            path=root/name
            if path.exists(): print(f"SYNTHETIC {name} tail:\n"+path.read_text(errors="replace")[-6000:],flush=True)
        raise
    finally:
        for app in reversed(apps): stop(app)
        stop(daemon)

def tuple_value(output):
    value=ast.literal_eval(output)
    assert isinstance(value,tuple) and len(value)==1
    return value[0]

class Atspi:
    def __init__(self,address): self.address=address
    def call(self,dest,path,method,*args):
        return command(["gdbus","call","--address",self.address,"--dest",dest,"--object-path",path,"--method",method,*args],timeout=5)
    def children(self,dest,path):
        value=self.call(dest,path,"org.a11y.atspi.Accessible.GetChildren")
        return re.findall(r"\('([^']*)',\s*(?:objectpath )?'([^']+)'\)",value)
    def name(self,dest,path):
        output=self.call(dest,path,"org.freedesktop.DBus.Properties.Get","org.a11y.atspi.Accessible","Name")
        # The GVariant wrapper is printed as (<...>,); preserve raw text only
        # from our isolated synthetic app, never any user's application tree.
        return output
    def role(self,dest,path):
        # AccessKit 0.22 exposes GetRole, not the optional GetRoleName.
        return self.call(dest,path,"org.a11y.atspi.Accessible.GetRole")
    def walk(self):
        pending=[("org.a11y.atspi.Registry","/org/a11y/atspi/accessible/root")];seen=set();nodes=[];self.errors=[]
        while pending and len(seen)<128:
            dest,path=pending.pop(0)
            if (dest,path) in seen or not dest or path.endswith("/null"):continue
            seen.add((dest,path))
            # Child traversal must not depend on an optional property/method
            # succeeding at the registry or application root.
            try:
                children=self.children(dest,path);pending.extend(children)
            except (RuntimeError,subprocess.TimeoutExpired) as exc:
                self.errors.append((dest,path,"children",str(exc)))
            try:
                name=self.name(dest,path);role=self.role(dest,path)
            except (RuntimeError,subprocess.TimeoutExpired) as exc:
                self.errors.append((dest,path,"name/role",str(exc)));continue
            nodes.append((dest,path,name,role))
        return nodes

def atspi_gate(binary,root):
    # Private session bus created by dbus-run-session; never change host desktop
    # accessibility or pretend a screen reader is running.
    bus_args=["gdbus","call","--session","--dest","org.a11y.Bus","--object-path","/org/a11y/bus","--method"]
    address=tuple_value(command(bus_args+["org.a11y.Bus.GetAddress"]))
    assert address.startswith("unix:"),f"unexpected accessibility bus {address}"
    command(bus_args+["org.freedesktop.DBus.Properties.Set","org.a11y.Status","IsEnabled","<true>"])
    assert "true" in command(bus_args+["org.freedesktop.DBus.Properties.Get","org.a11y.Status","IsEnabled"])
    at=Atspi(address)
    target=root/"axon-atspi.txt";fixture="Synthetic AT-SPI tiếng Việt\n";target.write_text(fixture,encoding="utf8")
    axon=start([binary,str(target)],root/"atspi-axon.log")
    try:
        focus_window("^Axon$",axon)
        def semantic_tree():
            nodes=at.walk();labels=[n[2] for n in nodes]
            exact=["Axon editor","Editor controls","Open files","Open file"]
            if all(f"<'{want}'>" in "".join(labels) for want in exact) and any("Synthetic AT-SPI tiếng Việt" in name for name in labels):
                return nodes
            return None
        try:
            nodes=wait_for(semantic_tree,30,"external AT-SPI tree with app/control/visible line labels")
        except RuntimeError:
            print("AT-SPI last external tree:",at.walk(),flush=True)
            print("AT-SPI traversal errors:",at.errors[:20],flush=True)
            raise
        for _,_,name,role in nodes:print(f"AT-SPI {role}: {name}",flush=True)
        control=next(n for n in nodes if "Open file" in n[2] and "Open files" not in n[2])
        name=tuple_value(at.call(control[0],control[1],"org.a11y.atspi.Action.GetName","0"))
        print(f"AT-SPI action {name} on Open file",flush=True)
        assert name, "no default action"
        assert "true" in at.call(control[0],control[1],"org.a11y.atspi.Action.DoAction","0")
        wait_for(lambda:any("Open UTF-8 file" in n[2] for n in at.walk()),20,"dialog opened through external AT-SPI action")
        key("Escape")
        def dialog_closed():
            current = semantic_tree()
            return current and not any("Open UTF-8 file" in n[2] for n in current)
        wait_for(dialog_closed,15,"dialog canceled and editor tree restored")
        assert target.read_text(encoding="utf8")==fixture
        print("PASS OS AT-SPI external client sees Axon/control/visible text and invokes Open action, Escape preserves file",flush=True)
    except BaseException:
        p=root/"atspi-axon.log"
        if p.exists():print(p.read_text(errors="replace")[-6000:],flush=True)
        raise
    finally: stop(axon)

def main():
    parser=argparse.ArgumentParser();parser.add_argument("mode",choices=["ime","atspi"]);parser.add_argument("binary");args=parser.parse_args()
    binary=str(Path(args.binary).resolve());assert Path(binary).is_file()
    with tempfile.TemporaryDirectory(prefix="axon-os-fixture-") as directory:
        root=Path(directory)
        if args.mode=="ime":ime_gate(binary,root)
        else:atspi_gate(binary,root)

if __name__=="__main__":main()
