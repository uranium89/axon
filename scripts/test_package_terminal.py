import tempfile
import unittest
from pathlib import Path

from package_terminal import EXE, archive, digest, verify


class PackageTests(unittest.TestCase):
    def test_repeatable_and_fail_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "pilot.zip"
            files = {EXE: b"program", "LICENSE": b"terms"}
            archive(path, files)
            original = path.read_bytes()
            archive(path, dict(reversed(list(files.items()))))
            self.assertEqual(original, path.read_bytes())
            checksum = f"{digest(original)}  pilot.zip\n"
            self.assertEqual(verify(path, checksum, files), b"program")
            with self.assertRaisesRegex(ValueError, "contents"):
                verify(path, checksum, {**files, EXE: b"wrong"})
            with self.assertRaisesRegex(ValueError, "entries"):
                verify(path, checksum, {EXE: b"program"})
            path.write_bytes(original + b"tampered")
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                verify(path, checksum, files)
