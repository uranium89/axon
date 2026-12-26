#!/usr/bin/env python3
"""Deterministic unit tests for `.github/scripts/select_ci.py` (#28, #31)."""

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

PORTABLE_SOURCES = {"crates/stub/src/lib.rs": "pub fn add(a: u32, b: u32) -> u32 { a + b }\n"}


def run_select(name_status: str, **kwargs):
    paths = select_ci.parse_name_status(name_status)
    kwargs.setdefault("repo_root", "/repo")
    kwargs.setdefault("source_overrides", PORTABLE_SOURCES)
    return select_ci.select_ci(paths, SAMPLE_METADATA, **kwargs)


class SelectCiTests(unittest.TestCase):
    def test_portable_cli_only_skips_macos_and_wasm(self):
        sel = run_select("M\tcrates/axon-cli/src/shaping_spike.rs\n")
        self.assertEqual(sel.mode, "scoped")
        self.assertEqual(sel.tier, "portable")
        self.assertTrue(sel.run_fmt)
        self.assertTrue(sel.run_native)
        self.assertFalse(sel.run_wasm)
        self.assertFalse(sel.check_wasm_core)
        self.assertEqual(sel.affected_crates, ["axon-cli"])
        self.assertEqual(sel.native_packages, ["axon-cli"])
        self.assertEqual(sel.native_os, ["ubuntu-latest"])

    def test_cli_with_std_process_keeps_all_three_oses(self):
        sel = run_select(
            "M\tcrates/axon-cli/examples/m0_startup_shaping.rs\n",
            source_overrides={
                "crates/axon-cli/examples/m0_startup_shaping.rs": "use std::process::Command;\n"
            },
        )
        self.assertEqual(sel.mode, "scoped")
        self.assertEqual(sel.tier, "os-specific")
        self.assertFalse(sel.run_wasm)
        self.assertEqual(
            sel.native_os, ["ubuntu-latest", "macos-latest", "windows-latest"]
        )

    def test_portable_buffer_and_core_run_linux_and_wasm_without_macos(self):
        sel = run_select("M\tcrates/axon-buffer/src/lib.rs\n")
        self.assertEqual(sel.mode, "scoped")
        self.assertEqual(sel.tier, "portable")
        self.assertTrue(sel.run_native)
        self.assertTrue(sel.run_wasm)
        self.assertTrue(sel.check_wasm_core)
        self.assertEqual(
            sel.affected_crates, ["axon-buffer", "axon-core", "axon-web"]
        )
        self.assertEqual(sel.native_os, ["ubuntu-latest"])

        core = run_select("M\tcrates/axon-core/src/lib.rs\n")
        self.assertEqual(core.tier, "portable")
        self.assertTrue(core.run_wasm)
        self.assertTrue(core.check_wasm_core)
        self.assertEqual(core.affected_crates, ["axon-core", "axon-web"])
        self.assertEqual(core.native_os, ["ubuntu-latest"])

    def test_web_only_runs_wasm_and_ubuntu_native(self):
        sel = run_select("M\tcrates/axon-web/browser.mjs\n")
        self.assertEqual(sel.mode, "scoped")
        self.assertEqual(sel.tier, "portable")
        self.assertTrue(sel.run_native)
        self.assertTrue(sel.run_wasm)
        self.assertFalse(sel.check_wasm_core)
        self.assertEqual(sel.affected_crates, ["axon-web"])
        self.assertEqual(sel.native_os, ["ubuntu-latest"])

    def test_platform_and_tui_keep_all_native_oses(self):
        for path, crate in [
            ("crates/axon-platform/src/native.rs", "axon-platform"),
            ("crates/axon-tui/src/lib.rs", "axon-tui"),
        ]:
            with self.subTest(crate=crate):
                sel = run_select(f"M\t{path}\n")
                self.assertEqual(sel.mode, "scoped")
                self.assertEqual(sel.tier, "os-specific")
                self.assertFalse(sel.run_wasm)
                self.assertEqual(sel.affected_crates, [crate])
                self.assertEqual(
                    sel.native_os,
                    ["ubuntu-latest", "macos-latest", "windows-latest"],
                )

    def test_os_specific_source_patterns_force_all_native_oses(self):
        samples = [
            '#[cfg(target_os = "macos")] fn f() {}',
            "#[cfg(unix)] fn f() {}",
            "#[cfg(windows)] fn f() {}",
            "use std::os::unix::fs::PermissionsExt;",
            "use std::fs::File;",
            'extern "C" { fn foo(); }',
            '#[link(name = "z")] extern "C" {}',
            "pub fn bad() { unsafe {} }",
        ]
        for snippet in samples:
            with self.subTest(snippet=snippet):
                sel = run_select(
                    "M\tcrates/axon-core/src/lib.rs\n",
                    source_overrides={"crates/axon-core/src/lib.rs": snippet},
                )
                self.assertEqual(sel.tier, "os-specific")
                self.assertEqual(
                    sel.native_os,
                    ["ubuntu-latest", "macos-latest", "windows-latest"],
                )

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
                self.assertEqual(sel.tier, "full")
                self.assertTrue(sel.run_native)
                self.assertTrue(sel.run_wasm)
                self.assertTrue(sel.check_wasm_core)
                self.assertEqual(sel.native_packages, [])

    def test_schedule_and_release_tags_force_full(self):
        sched = select_ci.select_ci(
            [], SAMPLE_METADATA, event_name="schedule"
        )
        self.assertEqual(sched.mode, "full")
        self.assertEqual(sched.tier, "full")
        self.assertEqual(
            sched.native_os, ["ubuntu-latest", "macos-latest", "windows-latest"]
        )

        tag = select_ci.select_ci(
            [], SAMPLE_METADATA, event_name="push", git_ref="refs/tags/v0.1.0-rc.1"
        )
        self.assertEqual(tag.mode, "full")
        self.assertEqual(tag.tier, "full")
        self.assertTrue(tag.run_wasm)

    def test_docs_only_skips_heavy_builds(self):
        sel = run_select(
            "M\tREADME.md\nM\tADR-001.md\nA\tdocs/ci-selection.md\n"
        )
        self.assertEqual(sel.mode, "docs-only")
        self.assertEqual(sel.tier, "docs-only")
        self.assertFalse(sel.run_fmt)
        self.assertFalse(sel.run_native)
        self.assertFalse(sel.run_wasm)
        self.assertFalse(sel.check_wasm_core)

    def test_rename_marks_both_source_and_destination_crates(self):
        sel = run_select(
            "R090\tcrates/axon-cli/src/helper.rs\tcrates/axon-platform/src/helper.rs\n"
        )
        self.assertEqual(sel.mode, "scoped")
        self.assertEqual(sel.tier, "os-specific")
        self.assertEqual(sel.affected_crates, ["axon-cli", "axon-platform"])
        self.assertFalse(sel.run_wasm)

    def test_deleted_source_conservatively_keeps_all_three_oses(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cli_dir = root / "crates" / "axon-cli" / "src"
            cli_dir.mkdir(parents=True)
            (cli_dir / "lib.rs").write_text("pub fn ok() {}\n", encoding="utf-8")
            meta = {
                "workspace_root": str(root),
                "workspace_members": ["axon-cli"],
                "packages": [
                    {
                        "id": "axon-cli",
                        "name": "axon-cli",
                        "manifest_path": str(root / "crates" / "axon-cli" / "Cargo.toml"),
                        "dependencies": [],
                    }
                ],
            }
            sel = select_ci.select_ci(
                ["crates/axon-cli/src/deleted.rs"],
                meta,
                repo_root=str(root),
            )
            self.assertEqual(sel.mode, "scoped")
            self.assertEqual(sel.tier, "os-specific")
            self.assertEqual(
                sel.native_os, ["ubuntu-latest", "macos-latest", "windows-latest"]
            )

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

    def test_cli_writes_github_output_for_portable_crate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            core_dir = root / "crates" / "axon-core" / "src"
            core_dir.mkdir(parents=True)
            (core_dir / "lib.rs").write_text("pub fn pure() {}\n", encoding="utf-8")
            meta_data = {
                "workspace_root": str(root),
                "workspace_members": ["axon-core"],
                "packages": [
                    {
                        "id": "axon-core",
                        "name": "axon-core",
                        "manifest_path": str(root / "crates" / "axon-core" / "Cargo.toml"),
                        "dependencies": [],
                    }
                ],
            }
            meta = root / "meta.json"
            diff = root / "diff.txt"
            out = root / "gh_out.txt"
            meta.write_text(json.dumps(meta_data), encoding="utf-8")
            diff.write_text("M\tcrates/axon-core/src/lib.rs\n", encoding="utf-8")
            rc = select_ci.main(
                [
                    "--metadata",
                    str(meta),
                    "--name-status-file",
                    str(diff),
                    "--repo-root",
                    str(root),
                    "--event",
                    "pull_request",
                    "--ref",
                    "refs/pull/1/merge",
                    "--github-output",
                    str(out),
                ]
            )
            self.assertEqual(rc, 0)
            content = out.read_text(encoding="utf-8")
            self.assertIn("mode=scoped\n", content)
            self.assertIn("tier=portable\n", content)
            self.assertIn('native_os_json=["ubuntu-latest"]\n', content)


if __name__ == "__main__":
    unittest.main()
