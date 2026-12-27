"""Linux-only packaged editor exercise on a disposable document."""
import fcntl
import os
import pty
import select
import struct
import subprocess
import termios
import time


def exercise(exe):
    doc = exe.parent / "pilot file.rs"
    original = "fn main() {} // 界🙂\r\n".encode()
    doc.write_bytes(original)
    master, slave = pty.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 120, 0, 0))
        before = termios.tcgetattr(slave)
        proc = subprocess.Popen([exe, doc], stdin=slave, stdout=slave, stderr=slave,
                                env={"TERM": "xterm-256color", "HOME": str(exe.parent)})
        def until(token):
            data = bytearray()
            deadline = time.monotonic() + 5
            while token not in data:
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"missing {token!r}, tail {data[:1000]!r}")
                if select.select([master], [], [], 0.1)[0]:
                    data.extend(os.read(master, 65536))

        try:
            until(b"Ctrl+Q")
            os.write(master, b"// \x11")
            until(b"iscard")
            if doc.read_bytes() != original:
                raise ValueError("dirty quit changed disk")
            os.write(master, b"\x1b")
            until(b"cancelled")
            os.write(master, b"\x13\x11")
            until(b"\x1b[?1049l")
            if proc.wait(timeout=5) or termios.tcgetattr(slave) != before:
                raise ValueError("exit or terminal restore failed")
            if doc.read_bytes() != b"// " + original:
                raise ValueError("saved bytes differ")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    finally:
        os.close(master)
        os.close(slave)
    print("PASS Linux PTY: edit, dirty quit, Escape, save UTF-8/CRLF, exit, termios restore")
