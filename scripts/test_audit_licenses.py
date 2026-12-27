"""Offline audit regression tests. No registry access required."""
import csv
import hashlib
import io
from pathlib import Path
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch

import audit_licenses as audit


class EvidenceTests(unittest.TestCase):
    def test_lock_matches_report(self):
        packages = tomllib.loads((audit.ROOT / "Cargo.lock").read_text())["package"]
        locked = {(p["name"], p["version"], p["source"], p["checksum"])
                  for p in packages if "source" in p}
        with (audit.ROOT / "docs/dependencies.csv").open(encoding="utf-8") as source:
            rows = list(csv.DictReader(source))
        self.assertEqual(len(rows), len(locked))
        self.assertEqual(locked, {(r["package"], r["version"], r["source"], r["sha256"])
                                  for r in rows})
        self.assertTrue(all(r["spdx"] and "/" not in r["spdx"] for r in rows))
        # Exact reviewed WASM graph: portable core plus existing protocol/JSON
        # dependency closure and reviewed portable regex closure (#110).
        # Keep this allowlist explicit; neither native
        # transport nor process/credential libraries may enter the web graph.
        self.assertEqual({r["package"] for r in rows if r["wasm_web"] == "1"}, {
            "ropey", "smallvec", "str_indices", "unicode-segmentation", "unicode-width",
            "serde", "serde_core", "serde_derive", "serde_json", "memchr", "itoa", "zmij",
            "proc-macro2", "quote", "syn", "unicode-ident",
            "regex", "regex-automata", "regex-syntax", "aho-corasick",
        })
        self.assertFalse(any(
            r["evidence"] != "archive" and "1" in (
                r["linux_cli"], r["wasm_web"], r["linux_server_test"],
                r["windows_server_test"]
            ) for r in rows
        ))
        self.assertTrue(any(r["package"] == "axum" and r["linux_server_test"] == "1"
                            and r["wasm_web"] == "0" for r in rows))
        self.assertTrue(any(r["package"] == "tokio" and r["windows_server_test"] == "1"
                            and r["wasm_web"] == "0" for r in rows))

    def test_nested_notice_and_checksum(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(audit, "CACHE", Path(tmp)):
            path = Path(tmp) / "index.crates.io-test" / "demo-1.crate"
            path.parent.mkdir()
            with tarfile.open(path, "w:gz") as bundle:
                for name, data in [
                    ("Cargo.toml", b'[package]\nname="demo"\nversion="1"\nlicense="MIT"'),
                    ("src/data/NOTICE", b"nested evidence"),
                ]:
                    entry = tarfile.TarInfo("demo-1/" + name)
                    entry.size = len(data)
                    bundle.addfile(entry, io.BytesIO(data))
            checksum = hashlib.sha256(path.read_bytes()).hexdigest()
            self.assertEqual(audit.archive_evidence("demo-1", checksum),
                             ("MIT", {"demo-1/src/data/NOTICE": "nested evidence"}))
            path.write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                audit.archive_evidence("demo-1", checksum)
