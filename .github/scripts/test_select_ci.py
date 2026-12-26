#!/usr/bin/env python3
"""Deterministic unit tests for `.github/scripts/select_ci.py` (issue #28)."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import select_ci  # noqa: E402

SAMPLE_METADATA = {
    "workspace_root": "/repo",
    "workspace_members": [
        "axon-buffer",
        "axon-core",
        "axon-platform",
        "axon-cli",
        "axon-tui",
        "axon-web",
    ],
    "packages": [
        {
            "id": "axon-buffer",
            "name": "axon-buffer",
            "manifest_path": "/repo/crates/axon-buffer/Cargo.toml",
            "dependencies": [],
        },
        {
            "id": "axon-core",
            "name": "axon-core",
            "manifest_path": "/repo/crates/axon-core/Cargo.toml",
            "dependencies": [
                {"name": "axon-buffer", "path": "/repo/crates/axon-buffer"},
            ],
        },
        {
            "id": "axon-platform",
            "name": "axon-platform",
            "manifest_path": "/repo/crates/axon-platform/Cargo.toml",
            "dependencies": [],
        },
        {
            "id": "axon-cli",
            "name": "axon-cli",
            "manifest_path": "/repo/crates/axon-cli/Cargo.toml",
            "dependencies": [],
        },
        {
            "id": "axon-tui",
            "name": "axon-tui",
            "manifest_path": "/repo/crates/axon-tui/Cargo.toml",
            "dependencies": [],
        },
        {
            "id": "axon-web",
            "name": "axon-web",
            "manifest_path": "/repo/crates/axon-web/Cargo.toml",
            "dependencies": [
                {"name": "axon-core", "path": "/repo/crates/axon-core"},
            ],
        },
    ],
}


def run_select(name_status: str, **kwargs):
    paths = select_ci.parse_name_status(name_status)
    return select_ci.select_ci(paths, SAMPLE_METADATA, repo_root="/repo", **kwargs)


class SelectCiTests(unittest.TestCase):
    def test_cli_only_skips_wasm_and_other_crates(self):
        sel = run_select("M\tcrates/axon-cli/src/lib.rs\n")
        self.assertEqual(sel.mode, "scoped")
        self.assertTrue(sel.run_fmt)
        self.assertTrue(sel.run_native)
        self.assertFalse(sel.run_wasm)
        self.assertFalse(sel.check_wasm_core)
        self.assertEqual(sel.affected_crates, ["axon-cli"])
        self.assertEqual(sel.native_packages, ["axon-cli"])
        self.assertEqual(
            sel.native_os, ["ubuntu-latest", "macos-latest", "windows-latest"]
        )

    def test_web_only_runs_wasm_and_ubuntu_native(self):
        sel = run_select("M\tcrates/axon-web/browser.mjs\n")
        self.assertEqual(sel.mode, "scoped")
        self.assertTrue(sel.run_native)
        self.assertTrue(sel.run_wasm)
        self.assertFalse(sel.check_wasm_core)
        self.assertEqual(sel.affected_crates, ["axon-web"])
        self.assertEqual(sel.native_os, ["ubuntu-latest"])

    def test_platform_only_keeps_all_native_oses_and_skips_wasm(self):
        sel = run_select("M\tcrates/axon-platform/src/native.rs\n")
        self.assertEqual(sel.mode, "scoped")
        self.assertTrue(sel.run_native)
        self.assertFalse(sel.run_wasm)
        self.assertEqual(sel.affected_crates, ["axon-platform"])
        self.assertEqual(
            sel.native_os, ["ubuntu-latest", "macos-latest", "windows-latest"]
        )

    def test_buffer_change_triggers_transitive_core_and_web_and_wasm(self):
        sel = run_select("M\tcrates/axon-buffer/src/lib.rs\n")
        self.assertEqual(sel.mode, "scoped")
        self.assertTrue(sel.run_native)
        self.assertTrue(sel.run_wasm)
        self.assertTrue(sel.check_wasm_core)
        self.assertEqual(
            sel.affected_crates, ["axon-buffer", "axon-core", "axon-web"]
        )
        self.assertEqual(
            sel.native_os, ["ubuntu-latest", "macos-latest", "windows-latest"]
        )

    def test_core_change_triggers_transitive_web_and_wasm(self):
        sel = run_select("M\tcrates/axon-core/src/lib.rs\n")
        self.assertEqual(sel.mode, "scoped")
        self.assertTrue(sel.run_wasm)
        self.assertTrue(sel.check_wasm_core)
        self.assertEqual(sel.affected_crates, ["axon-core", "axon-web"])

    def test_shared_config_and_workflow_trigger_full(self):
        for path in [
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".github/workflows/check.yml",
            ".github/scripts/select_ci.py",
            "crates/axon-cli/Cargo.toml",
        ]:
            with self.subTest(path=path):
                sel = run_select(f"M\t{path}\n")
                self.assertEqual(sel.mode, "full")
                self.assertTrue(sel.run_native)
                self.assertTrue(sel.run_wasm)
                self.assertTrue(sel.check_wasm_core)
                self.assertEqual(sel.native_packages, [])

    def test_docs_only_skips_heavy_builds(self):
        sel = run_select(
            "M\tREADME.md\nM\tADR-001.md\nA\tdocs/ci-selection.md\n"
        )
        self.assertEqual(sel.mode, "docs-only")
        self.assertFalse(sel.run_fmt)
        self.assertFalse(sel.run_native)
        self.assertFalse(sel.run_wasm)
        self.assertFalse(sel.check_wasm_core)

    def test_rename_marks_both_source_and_destination_crates(self):
        sel = run_select(
            "R090\tcrates/axon-cli/src/helper.rs\tcrates/axon-platform/src/helper.rs\n"
        )
        self.assertEqual(sel.mode, "scoped")
        self.assertEqual(sel.affected_crates, ["axon-cli", "axon-platform"])
        self.assertFalse(sel.run_wasm)

    def test_deletion_marks_owning_crate(self):
        sel = run_select("D\tcrates/axon-cli/src/old.rs\n")
        self.assertEqual(sel.mode, "scoped")
        self.assertEqual(sel.affected_crates, ["axon-cli"])

    def test_new_or_unknown_crate_fails_safe_to_full(self):
        for path in [
            "crates/axon-new/src/lib.rs",
            "random/untracked.txt",
        ]:
            with self.subTest(path=path):
                sel = run_select(f"A\t{path}\n")
                self.assertEqual(sel.mode, "full")

    def test_missing_or_empty_diff_and_manual_full_run(self):
        self.assertEqual(run_select("").mode, "full")
        self.assertEqual(
            select_ci.select_ci(
                ["crates/axon-cli/src/lib.rs"],
                SAMPLE_METADATA,
                repo_root="/repo",
                diff_failed=True,
                diff_reason="before sha missing",
            ).mode,
            "full",
        )
        self.assertEqual(
            select_ci.select_ci(
                ["docs/ci-selection.md"],
                SAMPLE_METADATA,
                repo_root="/repo",
                force_full=True,
            ).mode,
            "full",
        )

    def test_summary_gate_does_not_mask_failures(self):
        self.assertTrue(
            select_ci.evaluate_summary(
                changes_result="success",
                run_native=False,
                native_result="skipped",
                run_wasm=False,
                wasm_result="skipped",
            )[0]
        )
        self.assertFalse(
            select_ci.evaluate_summary(
                changes_result="success",
                run_native=True,
                native_result="skipped",
                run_wasm=False,
                wasm_result="skipped",
            )[0]
        )
        self.assertFalse(
            select_ci.evaluate_summary(
                changes_result="success",
                run_native=True,
                native_result="cancelled",
                run_wasm=False,
                wasm_result="skipped",
            )[0]
        )
        self.assertFalse(
            select_ci.evaluate_summary(
                changes_result="success",
                run_native=True,
                native_result="abandoned",
                run_wasm=True,
                wasm_result="success",
            )[0]
        )
        self.assertFalse(
            select_ci.evaluate_summary(
                changes_result="success",
                run_native=False,
                native_result="skipped",
                run_wasm=True,
                wasm_result="abandoned",
            )[0]
        )
        self.assertFalse(
            select_ci.evaluate_summary(
                changes_result="failure",
                run_native=False,
                native_result="skipped",
                run_wasm=False,
                wasm_result="skipped",
            )[0]
        )

    def test_cli_writes_github_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            meta = Path(tmp) / "meta.json"
            diff = Path(tmp) / "diff.txt"
            out = Path(tmp) / "gh_out.txt"
            meta.write_text(json.dumps(SAMPLE_METADATA), encoding="utf-8")
            diff.write_text("M\tcrates/axon-cli/src/lib.rs\n", encoding="utf-8")
            rc = select_ci.main(
                [
                    "--metadata",
                    str(meta),
                    "--name-status-file",
                    str(diff),
                    "--repo-root",
                    "/repo",
                    "--github-output",
                    str(out),
                ]
            )
            self.assertEqual(rc, 0)
            content = out.read_text(encoding="utf-8")
            self.assertIn("mode=scoped\n", content)
            self.assertIn("native_packages_args=-p axon-cli\n", content)
            self.assertIn("run_wasm=false\n", content)


if __name__ == "__main__":
    unittest.main()
