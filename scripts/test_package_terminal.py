import json
import tempfile
import unittest
from pathlib import Path

from package_terminal import EXE, archive, digest, verify, verify_manifest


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

    def test_manifest_checks_member_hashes_and_provenance(self):
        namespace = "https://example.invalid/spdx/fixture/digest"
        graph = json.dumps({"spdxVersion":"SPDX-2.3","documentNamespace":namespace,"comment":"lock "+"b"*64}).encode()
        files = {EXE: b"program", "LICENSE": b"terms", "THIRD_PARTY_NOTICES.txt": b"notices", "SBOM.spdx.json": graph}
        meta = {"commit": "a"*40, "target": "fixture", "lock_sha256": "b"*64,
                "checkout_lock_sha256": "c"*64, "profile": "release", "sbom_namespace":namespace,
                "sha256": {name: digest(data) for name,data in files.items()}}
        files["BUILD.json"] = json.dumps(meta).encode()
        self.assertEqual(verify_manifest(files), meta)
        with self.assertRaisesRegex(ValueError, "member hash"):
            verify_manifest({**files, "THIRD_PARTY_NOTICES.txt": b"wrong"})
        with self.assertRaisesRegex(ValueError, "required members"):
            verify_manifest({name:data for name,data in files.items() if name != "LICENSE"})
        with self.assertRaisesRegex(ValueError, "invalid checkout_lock_sha256"):
            verify_manifest({**files, "BUILD.json": json.dumps({**meta, "checkout_lock_sha256": "bad"}).encode()})
        with self.assertRaisesRegex(ValueError, "SBOM target/lock"):
            verify_manifest({**files, "BUILD.json": json.dumps({**meta, "target": "wrong"}).encode()})
        with self.assertRaisesRegex(ValueError, "invalid commit"):
            verify_manifest({**files, "BUILD.json": json.dumps({**meta, "commit": "bad"}).encode()})
